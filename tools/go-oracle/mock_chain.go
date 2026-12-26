package main

import (
	"context"
	"encoding/json"
	"fmt"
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
	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
	"github.com/0x3639/go-zenon-v1/internal/vm/verifier"
	"github.com/0x3639/go-zenon-v1/internal/vm/vmerr"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

const mockBlockTime = 10 * time.Second

// mockChain is a v1 node on the mock genesis without networking. It holds the keys of every
// pillar of the fixture, and time only moves when a momentum is inserted.
type mockChain struct {
	params     *common.ProtocolParams
	nomStore   *storage.VersionedStore
	chainCache *cache.ChainCache
	accounts   *chain.AccountPool
	momentums  *chain.MomentumPool
	points     *points.PointStore
	consensus  *engine.ConsensusSwitcher
	supervisor *supervisor.Supervisor
	momentumVM *supervisor.MomentumVM
	rpcServer  *rpc.Server

	// skipUpdates leaves the contract updates to the scenario.
	skipUpdates bool
}

func newMockChain(params *common.ProtocolParams) *mockChain {
	z := &mockChain{
		params:     params,
		nomStore:   must(storage.NewVersionedStore(storage.NewMemEngine(), storage.DefaultVersionedOptions())),
		chainCache: must(cache.NewChainCache(storage.NewMemEngine())),
	}
	built := must(genesis.BuildGenesis(mockGenesisConfig()))
	mustNoErr(z.nomStore.Add(1, built.GenesisHash, built.MomentumPatch))

	delegations := chain.NewDelegationIndex()
	sporks := chain.NewSporkIndex(params)
	z.accounts = chain.NewAccountPoolWithConfig(chain.AccountPoolConfig{Stable: z.nomStore})
	z.momentums = must(chain.NewMomentumPool(chain.MomentumPoolConfig{
		NomStore:        z.nomStore,
		ChainCache:      z.chainCache,
		SporkIndex:      sporks,
		TimestampIndex:  chain.NewTimestampIndex(),
		DelegationIndex: delegations,
		AccountPool:     z.accounts,
		Params:          params,
	}))

	consensusDB := storage.NewMemEngine()
	ticker := election.NewTickerFromParams(params)
	elections := must(election.NewElectionStore(consensusDB, election.DefaultLRUCap))
	z.points = must(points.NewPointStore(consensusDB, elections, ticker, delegations, z.momentums, election.DefaultLRUCap))
	dpos := must(engine.NewLegacyDposV1(elections, z.points, ticker, delegations, delegations, z.momentums))
	z.consensus = must(engine.NewConsensusSwitcher(dpos, types.ZeroHash, sporks))
	mustNoErr(z.consensus.Start(context.Background()))

	z.supervisor = supervisor.NewSupervisor(supervisor.SupervisorConfig{
		Registry:   supervisor.NewFullRegistry(params),
		Params:     params,
		EpochStats: z.consensus,
		ChainCache: z.chainCache,
	})
	z.momentumVM = supervisor.NewMomentumVM(z.supervisor)
	z.rpcServer = rpc.NewServer(rpc.Config{}, rpc.Backend{
		MomentumPool: z.momentums,
		AccountPool:  z.accounts,
		ChainCache:   z.chainCache,
		Consensus:    z.consensus,
		Supervisor:   z.supervisor,
		Params:       params,
		Clock:        common.NewMockClock(time.Unix(mockGenesisTimestamp, 0)),
	})
	return z
}

func (z *mockChain) close() {
	mustNoErr(z.consensus.Stop())
	mustNoErr(z.momentums.Close())
	mustNoErr(z.chainCache.Close())
	mustNoErr(z.nomStore.Close())
}

func (z *mockChain) frontier() *nom.Momentum { return must(z.momentums.Frontier()) }

// withFrontierStore runs read against the frontier momentum store.
func withFrontierStore[T any](z *mockChain, read func(ms *chain.MomentumStore) T) T {
	ms, release := z.momentums.GetFrontierMomentumStore()
	defer release()
	return read(ms)
}

// withFrontierAccount runs read against addr's frontier, unconfirmed blocks included.
func withFrontierAccount[T any](z *mockChain, addr types.Address, read func(as *chain.AccountStore) T) T {
	as, release := z.accounts.GetFrontierAccountStore(addr)
	defer release()
	return read(as)
}

func (z *mockChain) isSporkActive(id [32]byte) bool {
	return withFrontierStore(z, func(ms *chain.MomentumStore) bool { return ms.IsSporkActive(id) })
}

// slotProducer returns the pillar elected for the slot starting at ts.
func (z *mockChain) slotProducer(ts uint64) types.Address {
	return withFrontierStore(z, func(ms *chain.MomentumStore) types.Address {
		ticker := z.consensus.EpochTicker()
		tick := must(ticker.ToTick(ts))
		elected, _, err := z.points.ResolveElection(ms, tick)
		mustNoErr(err)
		return elected.Producers[(ts-ticker.TickStart(tick))/ticker.BlockTime]
	})
}

// insertMomentum lets the elected pillar produce the slot right after the frontier, then
// receive the contract calls that momentum confirmed and send the contract updates due.
//
// v1 itself does the second part at the start of the next slot, so with the key of the next
// producer (pillar.PillarWorker.ProduceSlot). The vectors keep the order they were first
// recorded in: which pillar pays for an Update decides the block hashes that follow.
func (z *mockChain) insertMomentum() {
	ctx := context.Background()
	ts := z.frontier().TimestampUnix + uint64(mockBlockTime/time.Second)
	key := keyPairOf(z.slotProducer(ts))

	selector := pillar.NewContentSelector(pillar.ContentSelectorConfig{
		MomentumPool: z.momentums,
		AccountPool:  z.accounts,
		MomentumVM:   z.momentumVM,
		Params:       z.params,
		StoreLoader:  z.momentums.GetMomentumStoreAt,
		SealVerifier: z.consensus,
	})
	built := must(selector.SelectAndBuildMomentum(ctx, pillar.BuildRequest{
		SlotStartTime: time.Unix(int64(ts), 0).UTC(), ProducerKey: key, NowUnix: ts,
	}))
	mustNoErr(z.momentums.AddMomentumTransaction(built.Tx))

	receiver := must(pillar.NewAutoReceiver(pillar.AutoReceiverConfig{
		MomentumPool: z.momentums, AccountPool: z.accounts, Supervisor: z.supervisor, EpochStats: z.consensus,
	}))
	must(receiver.GenerateRoundRobin(ctx, 0))
	if z.skipUpdates {
		return
	}
	updater := must(pillar.NewContractUpdater(pillar.ContractUpdaterConfig{
		MomentumPool: z.momentums, AccountPool: z.accounts, Supervisor: z.supervisor, CoinbaseKey: key, Params: z.params,
	}))
	must(updater.Run(ctx))
}

func (z *mockChain) insertMomentums(n int) {
	for range n {
		z.insertMomentum()
	}
}

func (z *mockChain) insertMomentumsTo(height uint64) {
	for z.frontier().Height < height {
		z.insertMomentum()
	}
}

func mockHeightAt(ts int64) uint64 {
	return uint64((ts-mockGenesisTimestamp)/10) + 1
}

func keyPairOf(addr types.Address) *wallet.KeyPair {
	for _, key := range AllKeyPairs {
		if key.Address == addr {
			return key
		}
	}
	panic(fmt.Sprintf("no key for %s", addr))
}

// verifierContext returns the admission context a node uses for a block on top of ms.
func (z *mockChain) verifierContext(ms *chain.MomentumStore) *verifier.Context {
	return verifier.NewStoreContext(ms, z.momentums, z.accounts, z.params).
		WithMomentumStoreLoader(z.momentums.GetMomentumStoreAt)
}

// submit completes b the way a wallet does (chain position, plasma, hash, signature), then
// admits it like a block received from outside. Nothing is stored when it returns an error.
func (z *mockChain) submit(b *nom.AccountBlock) (*nom.AccountBlock, error) {
	ms, release := z.momentums.GetFrontierMomentumStore()
	defer release()
	frontier := must(ms.FrontierHeader())
	previous := withFrontierAccount(z, b.Address, func(as *chain.AccountStore) types.HashHeight {
		return must(as.Identifier())
	})
	key := keyPairOf(b.Address)
	b.Version = z.params.Config().AccountBlockVersion
	b.ChainIdentifier = z.params.ChainIdentifier()
	b.PreviousHash, b.Height = previous.Hash, previous.Height+1
	b.PublicKey = key.Public
	if b.MomentumAcknowledged == types.ZeroHashHeight {
		b.MomentumAcknowledged = frontier.Identifier()
	}
	if b.Difficulty == 0 && b.FusedPlasma == 0 {
		mask := must(ms.SporkMaskAtHeight(b.MomentumAcknowledged.Height, z.params))
		base, err := pow.GetBasePlasmaForAccountBlock(b, mask)
		if err != nil {
			return nil, err
		}
		b.FusedPlasma = base
	}

	// The unsigned run fills in the fields execution decides (plasma, ChangesHash).
	draft, err := z.supervisor.ApplyBlock(z.verifierContext(ms), b, z.admissionRules(frontier))
	if err != nil {
		return nil, err
	}
	signed := draft.Block
	signed.Hash = signed.ComputeHash()
	signed.Signature = mustSign(key, signed.Hash[:])
	return signed, z.admit(signed)
}

func (z *mockChain) admissionRules(frontier *nom.Momentum) supervisor.ApplyOptions {
	return supervisor.ApplyOptions{
		StrictPoW:            true,
		ContractReceiveRules: vmerr.ContractReceiveRulesActiveWithParams(z.params, frontier.Height+1),
	}
}

// admit verifies and applies a complete block received from outside and adds it to the pool.
func (z *mockChain) admit(b *nom.AccountBlock) error {
	ms, release := z.momentums.GetFrontierMomentumStore()
	defer release()
	frontier := must(ms.FrontierHeader())
	options := z.admissionRules(frontier)
	options.External = true
	tx, err := z.supervisor.ApplyBlock(z.verifierContext(ms), b, options)
	if err != nil {
		return err
	}

	isDP := ms.IsSporkActive(z.params.Config().DynamicPlasmaSporkID)
	fusionPrice, workPrice := pow.ActivePrices(frontier.Version, frontier.NextFusionPrice, frontier.NextWorkPrice)
	return z.accounts.AddAccountBlockTransaction(tx, isDP, fusionPrice, workPrice)
}

func (z *mockChain) balance(addr types.Address, zts types.ZenonTokenStandard) common.Uint256 {
	return withFrontierAccount(z, addr, func(as *chain.AccountStore) common.Uint256 { return must(as.GetBalance(zts)) })
}

// send admits a UserSend that must be accepted.
func (z *mockChain) send(b *nom.AccountBlock) *nom.AccountBlock {
	b.BlockType = nom.BlockTypeUserSend
	return must(z.submit(b))
}

// receive admits the receive of an earlier confirmed send that must be accepted.
func (z *mockChain) receive(send *nom.AccountBlock) *nom.AccountBlock {
	return must(z.submit(receiveOf(send, nil)))
}

func receiveOf(send *nom.AccountBlock, data []byte) *nom.AccountBlock {
	return &nom.AccountBlock{
		BlockType: nom.BlockTypeUserReceive, Address: send.ToAddress, FromBlockHash: send.Hash, Data: data,
	}
}

// receiveAll receives every pending send of addr, oldest first.
func (z *mockChain) receiveAll(addr types.Address) []*nom.AccountBlock {
	var pending struct {
		List []struct {
			Hash types.Hash `json:"hash"`
		} `json:"list"`
	}
	z.rpc(&pending, "ledger.getUnreceivedBlocksByAddress", addr.String(), 0, 50)
	received := []*nom.AccountBlock{}
	for _, send := range pending.List {
		received = append(received, z.receive(&nom.AccountBlock{ToAddress: addr, Hash: send.Hash}))
	}
	return received
}

// rpc calls a JSON-RPC method of the node in-process and decodes its result into out.
func (z *mockChain) rpc(out any, method string, params ...any) {
	if params == nil {
		params = []any{}
	}
	request := must(json.Marshal(map[string]any{"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
	raw, _ := z.rpcServer.Dispatcher().HandlePayload(context.Background(), request)
	var response struct {
		Result json.RawMessage `json:"result"`
		Error  *rpc.RPCError   `json:"error"`
	}
	mustNoErr(json.Unmarshal(raw, &response))
	if response.Error != nil {
		panic(fmt.Sprintf("%s: %s", method, response.Error.Message))
	}
	mustNoErr(json.Unmarshal(response.Result, out))
}

// blockWhichReceives returns the confirmed receive of sendHash, or nil.
func (z *mockChain) blockWhichReceives(sendHash types.Hash) *nom.AccountBlock {
	return withFrontierStore(z, func(ms *chain.MomentumStore) *nom.AccountBlock {
		receive := getBlockWhichReceives(ms, sendHash)
		if receive == nil {
			return nil
		}
		return must(ms.GetAccountBlockByHash(receive.Hash))
	})
}

// contractError replays a contract receive on the state it was generated from and returns
// the error that made the contract method roll back, which the ledger does not record.
func (z *mockChain) contractError(receive *nom.AccountBlock) error {
	parent := withFrontierStore(z, func(ms *chain.MomentumStore) types.HashHeight {
		confirmed, _, err := ms.GetBlockConfirmationHeight(receive.Hash)
		mustNoErr(err)
		return must(ms.ByHeight(confirmed - 1)).Identifier()
	})
	ms, release, err := z.momentums.GetMomentumStoreAt(parent)
	mustNoErr(err)
	defer release()
	// The momentum may confirm earlier receives of the same contract.
	state := ms.GetAccountStore(receive.Address)
	for {
		next := z.nextReceive(receive.Address, must(state.Identifier()).Height)
		ctx := z.receiveContext(ms, state, next)
		defer ctx.Release()
		rollbackCause := z.replayReceive(ctx, next)
		if next.Hash == receive.Hash {
			return rollbackCause
		}
		state = ctx.GetAccountStore()
		mustNoErr(state.SetFrontier(next))
	}
}

// nextReceive returns the first confirmed receive of contract above height.
func (z *mockChain) nextReceive(contract types.Address, height uint64) *nom.AccountBlock {
	return withFrontierStore(z, func(ms *chain.MomentumStore) *nom.AccountBlock {
		for {
			height++
			block := must(ms.GetAccountStore(contract).ByHeight(height))
			if block.BlockType == nom.BlockTypeContractReceive {
				return block
			}
		}
	})
}

func (z *mockChain) receiveContext(ms *chain.MomentumStore, state *chain.AccountStore, receive *nom.AccountBlock) *supervisor.AccountVmContext {
	return supervisor.NewAccountVmContext(supervisor.AccountVmContextConfig{
		Address:          receive.Address,
		BaseAccountStore: state,
		MomentumStore:    ms,
		SporkHeight:      receive.MomentumAcknowledged.Height,
		Params:           z.params,
		EpochStats:       z.consensus,
		ChainCache:       z.chainCache,
		StoreLoader:      z.momentums.GetMomentumStoreAt,
	})
}

func (z *mockChain) replayReceive(ctx *supervisor.AccountVmContext, receive *nom.AccountBlock) error {
	tx, rollbackCause, err := z.supervisor.VM().GenerateEmbeddedReceive(ctx, receive.FromBlockHash, receive.MomentumAcknowledged)
	mustNoErr(err)
	if tx.Block.Hash != receive.Hash {
		panic(fmt.Sprintf("replaying receive %s gave %s", receive.Hash, tx.Block.Hash))
	}
	return rollbackCause
}

// missingSpork aborts a scenario whose parameters do not know the id a spork just got.
type missingSpork struct {
	name string
	id   types.Hash
}

// requireSporkID makes sure that the parameters implement the named spork under id.
func (z *mockChain) requireSporkID(name string, id types.Hash) {
	for _, def := range z.params.ImplementedSporks() {
		if def.Name == name {
			if types.Hash(def.ID) != id {
				panic(missingSpork{name, id})
			}
			return
		}
	}
	panic(fmt.Sprintf("unknown spork %s", name))
}

// activateSpork creates and activates a spork on chain, advances one momentum past its
// enforcement height, and returns the spork id with that height.
func (z *mockChain) activateSpork(implemented, name, description string) (types.Hash, uint64) {
	created := z.send(&nom.AccountBlock{
		Address:   Spork.Address,
		ToAddress: types.SporkContract,
		Data:      pack(spork.ABI(), "CreateSpork", name, description),
	})
	z.requireSporkID(implemented, created.Hash)
	z.insertMomentum()
	z.send(&nom.AccountBlock{
		Address:   Spork.Address,
		ToAddress: types.SporkContract,
		Data:      pack(spork.ABI(), "ActivateSpork", created.Hash),
	})
	z.insertMomentum()
	enforcement := z.sporkEnforcementHeight(created.Hash)
	z.insertMomentumsTo(enforcement + 1)
	if !z.isSporkActive(created.Hash) {
		panic(fmt.Sprintf("spork %s is not active at height %d", name, enforcement+1))
	}
	return created.Hash, enforcement
}

func (z *mockChain) sporkEnforcementHeight(id types.Hash) uint64 {
	var sporks struct {
		List []struct {
			ID                types.Hash `json:"id"`
			Activated         bool       `json:"activated"`
			EnforcementHeight uint64     `json:"enforcementHeight"`
		} `json:"list"`
	}
	z.rpc(&sporks, "embedded.spork.getAll", 0, 20)
	for _, s := range sporks.List {
		if s.ID == id && s.Activated {
			return s.EnforcementHeight
		}
	}
	panic(fmt.Sprintf("spork %s is not activated", id))
}

// runOnMockChain runs scenario on a fresh mock chain. A spork id is the hash of the block
// that creates it while v1 parameters are immutable, so a run that meets an id its
// parameters do not know is repeated with parameters that do.
func runOnMockChain[T any](configure func(cfg *common.ProtocolParamsConfig), scenario func(z *mockChain) T) T {
	params := must(common.AlphanetParams().With(func(cfg *common.ProtocolParamsConfig) {
		cfg.ChainIdentifier = mockGenesisConfig().ChainIdentifier
		if configure != nil {
			configure(cfg)
		}
	})).WithGenesis(mockGenesisTimestamp, Spork.Address)
	for {
		out, missing := tryOnMockChain(params, scenario)
		if missing == nil {
			return out
		}
		params = must(params.With(func(cfg *common.ProtocolParamsConfig) { setSporkID(cfg, missing.name, missing.id) }))
	}
}

func tryOnMockChain[T any](params *common.ProtocolParams, scenario func(z *mockChain) T) (out T, missing *missingSpork) {
	defer useSporkIDs(params)()
	z := newMockChain(params)
	defer z.close()
	defer func() {
		if r := recover(); r != nil {
			m, ok := r.(missingSpork)
			if !ok {
				panic(r)
			}
			missing = &m
		}
	}()
	return scenario(z), nil
}

// sporkIDs pairs every implemented spork with its parameter and with its variable in package
// types. Both name the same id on a real network, and v1's chain package reads the variable.
func sporkIDs(cfg *common.ProtocolParamsConfig) map[string]struct {
	param    *[32]byte
	variable *types.Hash
} {
	return map[string]struct {
		param    *[32]byte
		variable *types.Hash
	}{
		"AcceleratorSpork":        {&cfg.AcceleratorSporkID, &types.AcceleratorSpork},
		"HtlcSpork":               {&cfg.HtlcSporkID, &types.HtlcSpork},
		"PtlcSpork":               {&cfg.PtlcSporkID, &types.PtlcSpork},
		"BridgeAndLiquiditySpork": {&cfg.BridgeAndLiquiditySporkID, &types.BridgeAndLiquiditySpork},
		"Libp2pSpork":             {&cfg.Libp2pSporkID, &types.Libp2pSpork},
		"DynamicPlasmaSpork":      {&cfg.DynamicPlasmaSporkID, &types.DynamicPlasmaSpork},
		"EmbeddedRefundSpork":     {&cfg.EmbeddedRefundSporkID, &types.EmbeddedRefundSpork},
		"EpochRewardTermsSpork":   {&cfg.EpochRewardTermsSporkID, &types.EpochRewardTermsSpork},
	}
}

func setSporkID(cfg *common.ProtocolParamsConfig, name string, id types.Hash) {
	*sporkIDs(cfg)[name].param = id
	for i := range cfg.ImplementedSporks {
		if cfg.ImplementedSporks[i].Name == name {
			cfg.ImplementedSporks[i].ID = id
		}
	}
}

// useSporkIDs points package types at the ids of params and returns the function that
// undoes it. This is process-wide, so mock chains never run next to anything else.
func useSporkIDs(params *common.ProtocolParams) (restore func()) {
	cfg := params.Config()
	before := map[string]types.Hash{}
	for name, id := range sporkIDs(&cfg) {
		before[name] = *id.variable
		*id.variable = *id.param
	}
	return func() {
		for name, id := range sporkIDs(&cfg) {
			*id.variable = before[name]
		}
	}
}

// setEpochDuration keeps the values derived from the epoch length consistent.
func setEpochDuration(cfg *common.ProtocolParamsConfig, seconds uint64) {
	cfg.EpochDurationSec = seconds
	cfg.TicksPerEpoch = seconds / cfg.ElectionTickSec
	cfg.MomentumsPerEpoch = seconds / cfg.BlockTimeSec
}
