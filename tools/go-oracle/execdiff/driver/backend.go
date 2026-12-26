package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"time"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/chain/cache"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/consensus/election"
	"github.com/0x3639/go-zenon-v1/internal/consensus/engine"
	"github.com/0x3639/go-zenon-v1/internal/consensus/points"
	"github.com/0x3639/go-zenon-v1/internal/genesis"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/pillar"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/protocol/pipeline"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/storage/pebble"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
	"github.com/0x3639/go-zenon-v1/internal/vm/verifier"
	"github.com/0x3639/go-zenon-v1/internal/vm/vmerr"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

// Produced is one momentum made by a producer plus the reasons its contract receives reverted.
type Produced struct {
	Raw     []byte
	Reasons map[types.Hash]string
	Notes   []string
}

// Backend is one full node (chain, consensus, verifier, VM, pillar worker) driven in lockstep.
type Backend interface {
	Name() string
	Submit(blk *nom.AccountBlock) error
	Produce(t uint64) (*Produced, error)
	Import(raw []byte, t uint64) error
	Dump(path string) (int, error)
	Explain(raw []byte) ([]explainRow, error)
	Close()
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
	cancel context.CancelFunc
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

func NewGoNode(cfg *genesis.GenesisConfig, params *common.ProtocolParams, keys []*wallet.KeyPair) (*GoNode, types.Hash, error) {
	var zero types.Hash
	ctx, cancel := context.WithCancel(context.Background())
	hot := storage.NewHotStateCache(16 << 20)
	opts := storage.DefaultVersionedOptions()
	opts.FullDelete = true
	opts.StoreForwardPatches = true
	opts.HotCache = hot
	opts.KnownNewKey = storage.IsNomKnownNewKey
	nomEngine, err := newEngine(params)
	if err != nil {
		cancel()
		return nil, zero, err
	}
	ns, err := storage.NewVersionedStore(nomEngine, opts)
	if err != nil {
		cancel()
		return nil, zero, err
	}
	fail := func(e error) (*GoNode, types.Hash, error) { cancel(); return nil, zero, e }
	cc, err := cache.NewChainCache(storage.NewMemEngine())
	if err != nil {
		return fail(err)
	}
	if err := genesis.CheckGenesis(cfg); err != nil {
		return fail(err)
	}
	res, err := genesis.BuildGenesis(cfg)
	if err != nil {
		return fail(err)
	}
	if err := genesis.BindGenesisSporkAddress(ns, genesis.EffectiveSporkAddress(cfg)); err != nil {
		return fail(err)
	}
	if err := ns.Add(1, res.GenesisHash, res.MomentumPatch); err != nil {
		return fail(err)
	}
	sporkIdx := chain.NewSporkIndex(params)
	timeIdx := chain.NewTimestampIndex()
	deleg := chain.NewDelegationIndex()
	ap := chain.NewAccountPoolWithConfig(chain.AccountPoolConfig{Stable: ns})
	mp, err := chain.NewMomentumPool(chain.MomentumPoolConfig{
		NomStore: ns, ChainCache: cc, SporkIndex: sporkIdx, TimestampIndex: timeIdx,
		DelegationIndex: deleg, AccountPool: ap, Params: params,
	})
	if err != nil {
		return fail(err)
	}
	ticker := election.NewTickerFromParams(params)
	cdb, err := newEngine(params)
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
		ps: ps, work: map[types.Address]*pillar.PillarWorker{}, pipe: pipe, cancel: cancel}
	for _, k := range keys {
		w, err := pillar.NewPillarWorker(pillar.WorkerConfig{
			MomentumPool: mp, AccountPool: ap, MomentumVM: mvm, Supervisor: sup, ProducerKey: k,
			Params: params, EpochStats: cons, SealVerifier: cons, Clock: clock,
		})
		if err != nil {
			return fail(err)
		}
		n.work[k.Address] = w
	}
	return n, res.GenesisHash, nil
}

func (n *GoNode) Name() string { return "go" }
func (n *GoNode) Close()       { n.cancel() }

func (n *GoNode) apply(blk *nom.AccountBlock, strictPoW bool) (*chain.AccountBlockTransaction, error) {
	ms, rel := n.mp.GetFrontierMomentumStore()
	if ms == nil {
		return nil, errors.New("no frontier store")
	}
	defer rel()
	fr, err := ms.Frontier()
	if err != nil {
		return nil, err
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
	return tx, n.ap.AddAccountBlockTransaction(tx, isDP, pF, pW)
}

func (n *GoNode) Submit(blk *nom.AccountBlock) error {
	cp := *blk
	cp.Data = append([]byte(nil), blk.Data...)
	_, err := n.apply(&cp, true)
	return err
}

// SubmitUnchecked adds a block to the pool under the PoW rules for blocks inside a momentum, as a
// producer can that does not limit the difficulty.
func (n *GoNode) SubmitUnchecked(blk *nom.AccountBlock) error {
	_, err := n.apply(blk, false)
	return err
}

func (n *GoNode) producerAt(t uint64) (types.Address, error) {
	tk := n.cons.EpochTicker()
	tick, err := tk.ToTick(t)
	if err != nil {
		return types.ZeroAddress, err
	}
	st := tk.TickStart(tick)
	idx := int((t - st) / tk.BlockTime)
	ms, rel := n.mp.GetFrontierMomentumStore()
	if ms == nil {
		return types.ZeroAddress, errors.New("no store")
	}
	defer rel()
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
	who, err := n.producerAt(t)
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

func (n *GoNode) Import(raw []byte, t uint64) error {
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
	n.clock.SetUnix(int64(t))
	hookReset()
	r, err := n.pipe.ImportBatch(context.Background(), []*nom.DetailedMomentum{dm}, pipeline.ImportOptions{NowUnix: t})
	if err != nil {
		return err
	}
	fr, err := n.mp.Frontier()
	if err != nil {
		return err
	}
	if fr.Hash != dm.Momentum.Hash {
		return fmt.Errorf("import ok (%d) but frontier is %d %s", r.Imported, fr.Height, fr.Hash)
	}
	return nil
}

func (n *GoNode) Dump(path string) (int, error) {
	f, err := os.Create(path)
	if err != nil {
		return 0, err
	}
	defer f.Close()
	w := bufio.NewWriter(f)
	v := n.nom.AcquireView()
	defer v.Release()
	it, err := v.NewIter(nil, nil)
	if err != nil {
		return 0, err
	}
	defer it.Close()
	c := 0
	for ok := it.First(); ok; ok = it.Next() {
		fmt.Fprintf(w, "%x %x\n", it.Key(), it.Value())
		c++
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
		if _, err := n.apply(b, false); err != nil {
			row.ApplyErr = err.Error()
			out = append(out, row)
			break
		}
		out = append(out, row)
	}
	return out, nil
}

// ---------------------------------------------------------------- Rust child

type RustNode struct {
	cmd *exec.Cmd
	in  io.WriteCloser
	out *bufio.Reader
}

type rsResp struct {
	OK      bool            `json:"ok"`
	Err     string          `json:"err"`
	Genesis string          `json:"genesis"`
	M       string          `json:"m"`
	N       int             `json:"n"`
	Reasons [][]string      `json:"reasons"`
	Pool    []string        `json:"pool_errors"`
	Blocks  json.RawMessage `json:"blocks"`
}

func NewRustNode(bin string, gjson []byte, rsParams map[string]any, keys []*wallet.KeyPair) (*RustNode, types.Hash, error) {
	var zero types.Hash
	cmd := exec.Command(bin)
	cmd.Stderr = os.Stderr
	in, err := cmd.StdinPipe()
	if err != nil {
		return nil, zero, err
	}
	so, sw, err := os.Pipe()
	if err != nil {
		return nil, zero, err
	}
	cmd.ExtraFiles = []*os.File{sw}
	if err := cmd.Start(); err != nil {
		return nil, zero, err
	}
	sw.Close()
	r := &RustNode{cmd: cmd, in: in, out: bufio.NewReaderSize(so, 1<<20)}
	var ks []string
	for _, k := range keys {
		ks = append(ks, hex.EncodeToString(k.Private[:32]))
	}
	resp, err := r.do(map[string]any{"op": "init", "genesis": string(gjson), "params": rsParams, "keys": ks})
	if err != nil {
		return nil, zero, err
	}
	b, err := hex.DecodeString(resp.Genesis)
	if err != nil || len(b) != 32 {
		return nil, zero, fmt.Errorf("bad genesis hash %q", resp.Genesis)
	}
	return r, types.Hash(b), nil
}

func (r *RustNode) do(req map[string]any) (*rsResp, error) {
	b, err := json.Marshal(req)
	if err != nil {
		return nil, err
	}
	if _, err := r.in.Write(append(b, '\n')); err != nil {
		return nil, fmt.Errorf("rust child write: %w", err)
	}
	line, err := r.out.ReadBytes('\n')
	if err != nil {
		return nil, fmt.Errorf("rust child died: %w", err)
	}
	var resp rsResp
	if err := json.Unmarshal(line, &resp); err != nil {
		return nil, err
	}
	if !resp.OK {
		return &resp, errors.New(resp.Err)
	}
	return &resp, nil
}

func (r *RustNode) Name() string { return "rust" }
func (r *RustNode) Close() {
	_, _ = r.in.Write([]byte("{\"op\":\"quit\"}\n"))
	_ = r.in.Close()
	_ = r.cmd.Wait()
}
func (r *RustNode) Submit(blk *nom.AccountBlock) error {
	raw, err := blk.EncodeRLP()
	if err != nil {
		return err
	}
	_, err = r.do(map[string]any{"op": "submit", "block": hex.EncodeToString(raw)})
	return err
}
func (r *RustNode) Produce(t uint64) (*Produced, error) {
	resp, err := r.do(map[string]any{"op": "produce", "t": t})
	if err != nil {
		return nil, err
	}
	raw, err := hex.DecodeString(resp.M)
	if err != nil {
		return nil, err
	}
	p := &Produced{Raw: raw, Reasons: map[types.Hash]string{}, Notes: resp.Pool}
	for _, x := range resp.Reasons {
		b, _ := hex.DecodeString(x[0])
		p.Reasons[types.Hash(b)] = x[1]
	}
	return p, nil
}
func (r *RustNode) Import(raw []byte, t uint64) error {
	_, err := r.do(map[string]any{"op": "import", "m": hex.EncodeToString(raw)})
	return err
}
func (r *RustNode) Dump(path string) (int, error) {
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
	return out, json.Unmarshal(resp.Blocks, &out)
}
