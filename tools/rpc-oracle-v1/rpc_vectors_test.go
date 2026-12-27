// Golden JSON-RPC vectors taken from the real go-zenon-v1 RPC server.
//
// run.sh copies this file into internal/rpc of an exported go-zenon-v1 tree, where it builds on
// that package's own test environment (rpcTestEnv, makeKey, contractStorageKey, ...). Each
// scenario is a chain that go-zenon-v1 itself committed plus the raw bytes its dispatcher
// answered for a list of raw requests. The chain is dumped as momentum protobufs and state
// patches, so the Rust test replays the same state and compares responses byte by byte.
package rpc_test

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/chain/cache"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/consensus/election"
	"github.com/0x3639/go-zenon-v1/internal/consensus/engine"
	"github.com/0x3639/go-zenon-v1/internal/consensus/points"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/protocol"
	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
	"github.com/0x3639/go-zenon-v1/internal/vm/verifier"
)

// Responses above this size are recorded as length and SHA-256 only.
const vecMaxInlineResponse = 128 << 10

type vecMomentum struct {
	Momentum string `json:"momentum"`
	Changes  string `json:"changes"`
}

type vecPoolBlock struct {
	Block   string `json:"block"`
	Changes string `json:"changes"`
}

// vecCase is one request. Request and Response hold the raw bytes as text; bytes that are not
// valid UTF-8 are carried as hex instead. BatchResponseBudget is the server's MaxBatchResponseBytes
// where it is not the default, and Endpoints its Endpoints. Momentums and PoolBlocks count what the
// chain and the pool had been given when the request came, unless that was everything.
type vecCase struct {
	Request             string   `json:"request,omitempty"`
	RequestHex          string   `json:"request_hex,omitempty"`
	BatchResponseBudget int      `json:"batch_response_budget,omitempty"`
	Endpoints           []string `json:"endpoints,omitempty"`
	Response            string   `json:"response,omitempty"`
	ResponseHex         string   `json:"response_hex,omitempty"`
	ResponseLen         int      `json:"response_len,omitempty"`
	ResponseSHA256      string   `json:"response_sha256,omitempty"`
	NoReply             bool     `json:"no_reply,omitempty"`
	Momentums           int      `json:"momentums,omitempty"`
	PoolBlocks          int      `json:"pool_blocks,omitempty"`
}

type vecScenario struct {
	SporkAddress string         `json:"spork_address,omitempty"`
	Momentums    []vecMomentum  `json:"momentums"`
	Pool         []vecPoolBlock `json:"pool"`
	Cases        []vecCase      `json:"cases"`

	// See rpc_vectors_ended_test.go.
	ended []vecCase
}

type vecFile struct {
	Source    string                  `json:"source"`
	Scenarios map[string]*vecScenario `json:"scenarios"`
}

// vecEnv is one chain under construction together with the dump of everything committed to it.
type vecEnv struct {
	*rpcTestEnv
	t    *testing.T
	out  *vecScenario
	disp *rpc.Dispatcher
	// The scenario asks while the chain grows.
	growing bool
}

func vecHex(b []byte) string { return hex.EncodeToString(b) }

func (e *vecEnv) record(m *nom.Momentum, changes *storage.Patch) {
	e.t.Helper()
	raw, err := m.SerializeProto()
	if err != nil {
		e.t.Fatalf("serialize momentum %d: %v", m.Height, err)
	}
	e.out.Momentums = append(e.out.Momentums, vecMomentum{Momentum: vecHex(raw), Changes: vecHex(changes.Dump())})
}

// newVecEnv commits a genesis momentum over patch and attaches the real DPoS engine, which
// serves pillar weights and epoch statistics exactly as in a running node.
func newVecEnv(t *testing.T, genMom *nom.Momentum, patch *storage.Patch) *vecEnv {
	t.Helper()
	params := common.AlphanetParams()
	genTs := uint64(params.Config().GenesisTimestampSec)
	clk := common.NewMockClock(time.Unix(int64(genTs)+120, 0))
	producer := makeKey(1)

	nomEng := storage.NewMemEngine()
	nomStore, err := storage.NewVersionedStore(nomEng, storage.DefaultVersionedOptions())
	vecOK(t, err)
	cacheEng := storage.NewMemEngine()
	cc, err := cache.NewChainCache(cacheEng)
	vecOK(t, err)
	ap := chain.NewAccountPool(nomStore)
	delegIdx := chain.NewDelegationIndex()
	mp, err := chain.NewMomentumPool(chain.MomentumPoolConfig{
		NomStore: nomStore, ChainCache: cc, AccountPool: ap, Params: params, DelegationIndex: delegIdx,
	})
	vecOK(t, err)

	if genMom == nil {
		var content nom.MomentumContent
		if patch.Len() > 0 {
			content = nom.MomentumContent{vecGenesisBlock(t, params.ChainIdentifier(), patch)}
		}
		genMom = &nom.Momentum{
			Content:         content,
			Version:         1,
			ChainIdentifier: params.ChainIdentifier(),
			Height:          1,
			TimestampUnix:   genTs,
			ChangesHash:     patch.PatchHash(),
			PublicKey:       append([]byte(nil), producer.pub...),
		}
		genMom.Hash = genMom.ComputeHash()
		genMom.Signature = ed25519.Sign(producer.priv, genMom.Hash[:])
	}
	vecOK(t, mp.AddMomentumTransaction(&chain.MomentumTransaction{
		Detailed: &nom.DetailedMomentum{Momentum: genMom},
		Changes:  patch,
	}))

	sup := supervisor.NewSupervisor(supervisor.SupervisorConfig{
		Params: params, Registry: supervisor.NewFullRegistry(params),
	})
	tk := election.NewTickerFromParams(params)
	consEng := storage.NewMemEngine()
	es, err := election.NewElectionStore(consEng, election.DefaultLRUCap)
	vecOK(t, err)
	ps, err := points.NewPointStore(consEng, es, tk, mp.DelegationIndex(), mp, election.DefaultLRUCap)
	vecOK(t, err)
	dpos, err := engine.NewLegacyDposV1(es, ps, tk, mp.DelegationIndex(), mp.DelegationIndex(), mp)
	vecOK(t, err)

	env := &rpcTestEnv{
		nomEng: nomEng, nomStore: nomStore, cacheEng: cacheEng, cc: cc, ap: ap, mp: mp,
		sup: sup, mvm: supervisor.NewMomentumVM(sup), params: params, clock: clk,
		producer: producer, genesis: genMom,
	}
	env.backend = rpc.Backend{
		MomentumPool: mp, AccountPool: ap, ChainCache: cc, Consensus: dpos, Supervisor: sup, Params: params,
		Network: staticNetworkProvider{info: rpc.NetworkInfoResponse{
			NumPeers: 2,
			Peers: []rpc.PeerNetworkInfo{
				{PublicKey: strings.Repeat("ab", 64), IP: "10.0.0.2", Name: "peer-1"},
				{PublicKey: strings.Repeat("01", 64), IP: "2001:db8::7", Name: "peer <2> & \u2028"},
			},
			Self: rpc.PeerNetworkInfo{PublicKey: strings.Repeat("cd", 64), IP: "127.0.0.1", Name: "*self*"},
		}},
		Sync:    staticSyncProvider{info: protocol.SyncInfo{State: protocol.SyncStateSyncDone, CurrentHeight: 7, TargetHeight: 9}},
		Process: rpc.ProcessInfo{Version: "v1.0.0-test", Commit: "deadbeef"},
		Clock:   clk,
	}
	e := &vecEnv{rpcTestEnv: env, t: t, out: &vecScenario{Momentums: []vecMomentum{}, Pool: []vecPoolBlock{}}}
	e.record(genMom, patch)
	return e
}

// vecGenesisBlock adds one genesis account block to a seeded genesis patch, laid out as
// genesis.BuildGenesis does. State never changes in a momentum without account blocks, and
// zenon-rs relies on that when it derives its plasma and spork cache.
func vecGenesisBlock(t *testing.T, chainID uint64, patch *storage.Patch) types.AccountHeader {
	t.Helper()
	b := &nom.AccountBlock{
		Version: 1, ChainIdentifier: chainID, BlockType: nom.BlockTypeGenesisReceive,
		Height: 1, Address: makeKey(60).addr, ChangesHash: storage.NewPatch().PatchHash(),
	}
	b.Hash = b.ComputeHash()
	raw, err := b.SerializeProto()
	vecOK(t, err)
	one := binary.BigEndian.AppendUint64(nil, 1)
	account := append([]byte{0x03}, b.Address[:]...)
	key := func(prefix []byte, tail ...byte) []byte { return append(append([]byte(nil), prefix...), tail...) }
	patch.Put(key(account, 0x00), nom.SerializeHashHeightProto(b.Identifier()))
	patch.Put(append(key(account, 0x01), b.Hash[:]...), one)
	patch.Put(append(key(account, 0x02), one...), raw)
	patch.Put(append([]byte{0x05}, b.Hash[:]...), one)
	patch.Put(append([]byte{0x09}, b.Hash[:]...), nom.SerializeAccountHeaderProto(b.Header()))
	patch.Put(append([]byte{0x08}, b.Address[:]...), make([]byte, 32))
	return b.Header()
}

func vecOK(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

// commit executes blocks through the real momentum VM and commits the result.
func (e *vecEnv) commit(dtSec uint64, blocks ...*nom.AccountBlock) *nom.Momentum {
	e.t.Helper()
	ms, rel := e.mp.GetFrontierMomentumStore()
	parent, _ := ms.Frontier()
	e.clock.Set(time.Unix(int64(parent.TimestampUnix+dtSec)+60, 0))
	content := make([]types.AccountHeader, len(blocks))
	for i, blk := range blocks {
		content[i] = blk.Header()
	}
	tx, err := e.mvm.ApplyMomentum(ms, &nom.DetailedMomentum{
		Momentum: &nom.Momentum{
			Version: 1, ChainIdentifier: e.params.ChainIdentifier(),
			PreviousHash: parent.Hash, Height: parent.Height + 1,
			TimestampUnix: parent.TimestampUnix + dtSec, Content: content,
			PublicKey: append([]byte(nil), e.producer.pub...),
		},
		AccountBlocks: blocks,
	}, supervisor.ApplyMomentumOptions{
		BuildChangesHash: true, SkipHeaderVerify: true,
		NowUnix: uint64(e.clock.Now().Unix()), StoreLoader: e.mp.GetMomentumStoreAt,
	})
	rel()
	if err != nil {
		e.t.Fatalf("ApplyMomentum h=%d: %v", parent.Height+1, err)
	}
	m := tx.Detailed.Momentum
	m.Hash = m.ComputeHash()
	m.Signature = ed25519.Sign(e.producer.priv, m.Hash[:])
	vecOK(e.t, e.mp.AddMomentumTransaction(tx))
	e.record(m, tx.Changes)
	return m
}

// commitRaw commits m over an arbitrary patch without executing anything.
func (e *vecEnv) commitRaw(m *nom.Momentum, p *storage.Patch) *nom.Momentum {
	e.t.Helper()
	ms, rel := e.mp.GetFrontierMomentumStore()
	parent, _ := ms.Frontier()
	rel()
	m.ChainIdentifier = e.params.ChainIdentifier()
	m.PreviousHash = parent.Hash
	m.Height = parent.Height + 1
	m.TimestampUnix = parent.TimestampUnix + 10
	m.PublicKey = append([]byte(nil), e.producer.pub...)
	m.ChangesHash = p.PatchHash()
	m.Hash = m.ComputeHash()
	m.Signature = ed25519.Sign(e.producer.priv, m.Hash[:])
	vecOK(e.t, e.mp.AddMomentumTransaction(&chain.MomentumTransaction{
		Detailed: &nom.DetailedMomentum{Momentum: m}, Changes: p,
	}))
	e.record(m, p)
	return m
}

func (e *vecEnv) userBlock(k testKey, height uint64, prev types.Hash, ack *nom.Momentum, b nom.AccountBlock) *nom.AccountBlock {
	b.Version = 1
	b.ChainIdentifier = e.params.ChainIdentifier()
	b.Height = height
	b.PreviousHash = prev
	b.MomentumAcknowledged = ack.Identifier()
	b.Address = k.addr
	return signUserBlock(e.t, k, &b)
}

// contractReceive lets the VM generate the contract's receive of its next inbound send.
func (e *vecEnv) contractReceive(contract types.Address, from types.Hash, ack *nom.Momentum) *chain.AccountBlockTransaction {
	e.t.Helper()
	ms, rel := e.mp.GetFrontierMomentumStore()
	defer rel()
	vctx := verifier.NewStoreContext(ms, e.mp, e.ap, e.params).WithMomentumStoreLoader(e.mp.GetMomentumStoreAt)
	tx, methodErr, err := e.sup.GenerateContractReceive(vctx, contract, from, ack.Identifier(), e.mp.GetMomentumStoreAt)
	if err != nil || methodErr != nil {
		e.t.Fatalf("contract receive on %s: method=%v fatal=%v", contract, methodErr, err)
	}
	return tx
}

// userTx executes a user block against the pool frontier.
func (e *vecEnv) userTx(b *nom.AccountBlock) *chain.AccountBlockTransaction {
	e.t.Helper()
	ms, rel := e.mp.GetFrontierMomentumStore()
	defer rel()
	vctx := verifier.NewStoreContext(ms, e.mp, e.ap, e.params).WithMomentumStoreLoader(e.mp.GetMomentumStoreAt)
	tx, err := e.sup.ApplyBlock(vctx, b, supervisor.ApplyOptions{External: true, SkipVerify: true})
	if err != nil {
		e.t.Fatalf("apply user block: %v", err)
	}
	return tx
}

func (e *vecEnv) pool(tx *chain.AccountBlockTransaction) {
	e.t.Helper()
	vecOK(e.t, e.ap.ForceAddAccountBlockTransaction(tx))
	raw, err := tx.Block.SerializeProto()
	vecOK(e.t, err)
	e.out.Pool = append(e.out.Pool, vecPoolBlock{Block: vecHex(raw), Changes: vecHex(tx.Changes.Dump())})
}

func (e *vecEnv) dispatcher() *rpc.Dispatcher {
	if e.disp == nil {
		e.disp = rpc.NewServer(rpc.DefaultConfig(), e.backend).Dispatcher()
	}
	return e.disp
}

func (e *vecEnv) raw(req []byte) {
	e.t.Helper()
	e.rawTo(e.dispatcher(), req)
}

// rawTo records what d answers to the payload req.
func (e *vecEnv) rawTo(d *rpc.Dispatcher, req []byte) {
	e.t.Helper()
	c := vecAnswer(context.Background(), d, req)
	if e.growing {
		c.Momentums, c.PoolBlocks = len(e.out.Momentums), len(e.out.Pool)
	}
	e.out.Cases = append(e.out.Cases, c)
	if !e.growing {
		e.askEnded(string(req))
	}
}

func vecAnswer(ctx context.Context, d *rpc.Dispatcher, req []byte) vecCase {
	resp, ok := d.HandlePayload(ctx, req)
	c := vecCase{NoReply: !ok}
	if utf8.Valid(req) {
		c.Request = string(req)
	} else {
		c.RequestHex = vecHex(req)
	}
	if ok {
		switch {
		case len(resp) > vecMaxInlineResponse:
			sum := sha256.Sum256(resp)
			c.ResponseLen, c.ResponseSHA256 = len(resp), vecHex(sum[:])
		case utf8.Valid(resp):
			c.Response = string(resp)
		default:
			c.ResponseHex = vecHex(resp)
		}
	}
	return c
}

// call records method with params, given as Go values or json.RawMessage.
func (e *vecEnv) call(method string, params ...any) {
	e.t.Helper()
	if params == nil {
		params = []any{}
	}
	raw, err := json.Marshal(params)
	vecOK(e.t, err)
	id := len(e.out.Cases) + 1
	e.raw([]byte(fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":%q,"params":%s}`, id, method, raw)))
}

// ok is call for a method that must succeed, so a vector never pins an unintended error.
func (e *vecEnv) ok(method string, params ...any) {
	e.t.Helper()
	e.call(method, params...)
	if last := e.out.Cases[len(e.out.Cases)-1]; strings.Contains(last.Response[:min(len(last.Response), 64)], `"error"`) {
		e.t.Fatalf("%s: unexpected error %s", method, last.Response)
	}
}

func u256(v uint64) common.Uint256 { return common.FromUint64(v) }

var vecToken = types.ZenonTokenStandard{0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa}

// vecNasty exercises Go's JSON string escaping: HTML characters, control characters, line
// separators, a genuine U+FFFD, an astral character and bytes that are not UTF-8.
var vecNasty = "<a>&\"\\/\b\f\n\r\t\x00\x1f\x7f\u2028\u2029\ufffd\U0001f600" + "\xff\xc3(\xed\xa0\x80\xe2\x82"

type vecSeed struct {
	t *testing.T
	p *storage.Patch
}

func (s vecSeed) put(contract types.Address, key, value []byte) {
	s.p.Put(contractStorageKey(contract, key), value)
}

func (s vecSeed) pack(raw []byte, err error) []byte {
	s.t.Helper()
	vecOK(s.t, err)
	return raw
}

func vecWrite(t *testing.T, name string, scenarios map[string]*vecScenario) {
	t.Helper()
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	vecOK(t, enc.Encode(vecFile{Source: os.Getenv("RPC_VECTORS_SOURCE"), Scenarios: scenarios}))
	vecOK(t, os.WriteFile(filepath.Join(dir, name), buf.Bytes(), 0o644))
	for sc, s := range scenarios {
		t.Logf("%s %s: %d momentums, %d cases", name, sc, len(s.Momentums), len(s.Cases))
	}
}

// vecResults holds the scenarios of rpc_v1_results.json; every scenario file adds its own.
var vecResults = map[string]func(*testing.T) *vecScenario{}

func TestWriteRPCResultVectors(t *testing.T) {
	scenarios := map[string]*vecScenario{}
	for name, build := range vecResults {
		scenarios[name] = build(t)
	}
	vecWrite(t, "rpc_v1_results.json", scenarios)
}
