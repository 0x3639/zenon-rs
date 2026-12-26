package main

import (
	"encoding/binary"
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/chain/cache"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/storage/pebble"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
)

type ChainVectors struct {
	Meta              VectorMeta                `json:"meta"`
	AddAccountBlockTx AddAccountBlockTxScenario `json:"add_account_block_tx_scenario"`
	CacheScenario     CacheScenarioVector       `json:"cache_scenario"`
	MomentumQueries   MomentumQueriesVector     `json:"momentum_queries"`
}

type ChainKVEntry struct {
	KeyHex   string `json:"key_hex"`
	ValueHex string `json:"value_hex"`
}

type ChainAccountHeaderVector struct {
	Address string `json:"address"`
	HashHex string `json:"hash_hex"`
	Height  uint64 `json:"height"`
}

// --- Section 1: AddAccountBlockTransaction ---

type ChainTxAddresses struct {
	Alice          string `json:"alice"`
	Bob            string `json:"bob"`
	PlasmaContract string `json:"plasma_contract"`
	PillarContract string `json:"pillar_contract"`
}

type ChainBalanceCheck struct {
	Address               string `json:"address"`
	ZnnBalanceDec         string `json:"znn_balance_dec"`
	QsrBalanceDec         string `json:"qsr_balance_dec"`
	MomentumZnnBalanceDec string `json:"momentum_znn_balance_dec"`
}

type BlockConfirmationCheck struct {
	BlockHashHex string `json:"block_hash_hex"`
	Height       uint64 `json:"height"`
}

type BlockReceiverCheck struct {
	SendHashHex     string  `json:"send_hash_hex"`
	ReceiverHashHex *string `json:"receiver_hash_hex,omitempty"`
}

type MailboxCheck struct {
	Address             string                    `json:"address"`
	UnreceivedHashesHex []string                  `json:"unreceived_hashes_hex"`
	SequencerSize       uint64                    `json:"sequencer_size"`
	SequencerFront      *ChainAccountHeaderVector `json:"sequencer_front,omitempty"`
}

type AccountFrontierCheck struct {
	Address string `json:"address"`
	Height  uint64 `json:"height"`
	HashHex string `json:"hash_hex"`
}

type AddAccountBlockTxStep struct {
	Name                          string                   `json:"name"`
	SetMomentumBeforeStepProtoHex string                   `json:"set_momentum_before_step_proto_hex,omitempty"`
	MomentumFrontierHeightBefore  uint64                   `json:"momentum_frontier_height_before"`
	Header                        ChainAccountHeaderVector `json:"header"`
	IsNilPatch                    bool                     `json:"is_nil_patch"`
	AccountPatchDumpHex           string                   `json:"account_patch_dump_hex"`
	AccountPatchHashHex           string                   `json:"account_patch_hash_hex"`
	AccountBlockProtoHex          string                   `json:"account_block_proto_hex,omitempty"`
	DescendantHashesHex           []string                 `json:"descendant_hashes_hex"`
	ExpectedError                 *string                  `json:"expected_error,omitempty"`
	ChangesDumpHex                string                   `json:"changes_dump_hex"`
	ChangesHashHex                string                   `json:"changes_hash_hex"`
	StoreKVCount                  int                      `json:"store_kv_count"`
	Balances                      []ChainBalanceCheck      `json:"balances"`
	ConfirmationHeights           []BlockConfirmationCheck `json:"confirmation_heights"`
	Receivers                     []BlockReceiverCheck     `json:"receivers"`
	Mailboxes                     []MailboxCheck           `json:"mailboxes"`
	AccountFrontiers              []AccountFrontierCheck   `json:"account_frontiers"`
}

type AddAccountBlockTxScenario struct {
	Addresses ChainTxAddresses        `json:"addresses"`
	Steps     []AddAccountBlockTxStep `json:"steps"`
}

// --- Section 2: CacheExtractor, CacheDbManager, CacheStore ---

type CacheAddresses struct {
	Alice          string `json:"alice"`
	Bob            string `json:"bob"`
	PlasmaContract string `json:"plasma_contract"`
	SporkContract  string `json:"spork_contract"`
}

type CacheSporkIDs struct {
	DynamicPlasmaHex      string `json:"dynamic_plasma_id_hex"`
	HtlcHex               string `json:"htlc_id_hex"`
	BridgeAndLiquidityHex string `json:"bridge_and_liquidity_id_hex"`
}

type CacheExtractorCase struct {
	Name                  string   `json:"name"`
	BaseHeight            uint64   `json:"base_height"`
	BaseHashHex           string   `json:"base_hash_hex"`
	BaseCommittedPatchHex string   `json:"base_committed_patch_hex"`
	MomentumHeight        uint64   `json:"momentum_height"`
	MomentumHashHex       string   `json:"momentum_hash_hex"`
	AccountBlocksProtoHex []string `json:"account_blocks_proto_hex"`
	InputChangesDumpHex   string   `json:"input_changes_dump_hex"`
	InputChangesHashHex   string   `json:"input_changes_hash_hex"`
	ExtractedPatchDumpHex string   `json:"extracted_patch_dump_hex"`
	ExtractedPatchHashHex string   `json:"extracted_patch_hash_hex"`
}

type CacheHistoricalReadCheck struct {
	QueryHeight         uint64 `json:"query_height"`
	QueryHashHex        string `json:"query_hash_hex"`
	StoreIsNil          bool   `json:"store_is_nil"`
	AliceFusedDec       string `json:"alice_fused_dec,omitempty"`
	BobFusedDec         string `json:"bob_fused_dec,omitempty"`
	AliceChainPlasmaDec string `json:"alice_chain_plasma_dec,omitempty"`
	DynamicPlasmaActive bool   `json:"dynamic_plasma_active"`
	HtlcActive          bool   `json:"htlc_active"`
	BridgeActive        bool   `json:"bridge_active"`
}

type CacheCheckpointVector struct {
	FrontierHeight  uint64                     `json:"frontier_height"`
	FrontierHashHex string                     `json:"frontier_hash_hex"`
	RollbackHeights []uint64                   `json:"rollback_heights"`
	RawDBCount      int                        `json:"raw_db_count"`
	RawDBSHA3Hex    string                     `json:"raw_db_sha3_hex"`
	RawDBEntries    []ChainKVEntry             `json:"raw_db_entries"`
	StorageEntries  []ChainKVEntry             `json:"storage_entries"`
	HistoricalReads []CacheHistoricalReadCheck `json:"historical_reads"`
}

type CacheManagerOp struct {
	Name          string                 `json:"name"`
	OpKind        string                 `json:"op_kind"` // "add", "pop", "compact", "stop"
	Height        uint64                 `json:"height,omitempty"`
	HashHex       string                 `json:"hash_hex,omitempty"`
	PatchDumpHex  string                 `json:"patch_dump_hex,omitempty"`
	ExpectedError *string                `json:"expected_error,omitempty"`
	Checkpoint    *CacheCheckpointVector `json:"checkpoint,omitempty"`
}

type CacheManagerLifecycleVector struct {
	RollbackCacheSize int              `json:"rollback_cache_size"`
	Ops               []CacheManagerOp `json:"ops"`
}

type CacheScenarioVector struct {
	Addresses        CacheAddresses              `json:"addresses"`
	Sporks           CacheSporkIDs               `json:"sporks"`
	ExtractorCases   []CacheExtractorCase        `json:"extractor_cases"`
	ManagerLifecycle CacheManagerLifecycleVector `json:"manager_lifecycle"`
}

// --- Section 3: GetMomentumsByHeight & GetMomentumBeforeTime ---

type ChainMomentumEntry struct {
	Height       uint64 `json:"height"`
	HashHex      string `json:"hash_hex"`
	TimestampSec int64  `json:"timestamp_sec"`
	ProtoHex     string `json:"proto_hex"`
}

type GetMomentumsByHeightCase struct {
	Name              string   `json:"name"`
	Height            uint64   `json:"height"`
	Higher            bool     `json:"higher"`
	Count             uint64   `json:"count"`
	ExpectedHeights   []uint64 `json:"expected_heights"`
	ExpectedHashesHex []string `json:"expected_hashes_hex"`
	ExpectedError     *string  `json:"expected_error,omitempty"`
}

type GetMomentumsByHashCase struct {
	Name            string   `json:"name"`
	HashHex         string   `json:"hash_hex"`
	Higher          bool     `json:"higher"`
	Count           uint64   `json:"count"`
	ExpectedHeights []uint64 `json:"expected_heights"`
	ExpectedError   *string  `json:"expected_error,omitempty"`
}

type HoleBelowFrontierCase struct {
	FrontierMomentumProtoHex string `json:"frontier_momentum_proto_hex"`
	QueryHeight              uint64 `json:"query_height"`
	Higher                   bool   `json:"higher"`
	Count                    uint64 `json:"count"`
	ExpectedError            string `json:"expected_error"`
}

type GetMomentumBeforeTimeCase struct {
	Name            string  `json:"name"`
	QuerySec        int64   `json:"query_sec"`
	QueryNsec       int64   `json:"query_nsec"`
	ExpectedHeight  *uint64 `json:"expected_height,omitempty"`
	ExpectedHashHex *string `json:"expected_hash_hex,omitempty"`
	ExpectedError   *string `json:"expected_error,omitempty"`
}

type MomentumQueriesVector struct {
	ChainMomentums    []ChainMomentumEntry        `json:"chain_momentums"`
	ByHeightCases     []GetMomentumsByHeightCase  `json:"by_height_cases"`
	ByHashCases       []GetMomentumsByHashCase    `json:"by_hash_cases"`
	HoleBelowFrontier HoleBelowFrontierCase       `json:"hole_below_frontier"`
	BeforeTimeCases   []GetMomentumBeforeTimeCase `json:"before_time_cases"`
}

// --- Deterministic helpers ---

func detChainAddr(label string) types.Address {
	pub := crypto.SHA3256([]byte(label))
	return types.PubKeyToAddress(pub[:])
}

func detChainHash(label string) types.Hash {
	return types.NewHash([]byte(label))
}

func makeDetMomentum(height uint64, prevHash types.Hash, tsSec int64) *nom.Momentum {
	m := &nom.Momentum{
		Version:         1,
		ChainIdentifier: 100,
		Height:          height,
		PreviousHash:    prevHash,
		TimestampUnix:   uint64(tsSec),
		Content:         nom.MomentumContent{},
	}
	m.Hash = m.ComputeHash()
	return m
}

// newEmptyMomentumStore is a writable momentum store over an empty base.
func newEmptyMomentumStore() *chain.MomentumStore {
	return chain.NewMomentumStoreOverlay(storage.NewFlatOverlay(storage.NewMemEngine(), nil, nil), nil, nil)
}

// buildAccountTxPatch stages mutate on top of ms and returns the patch the account pool
// stores for block: its state changes plus the frontier keys of every descendant and of
// block itself, in that order (chain/account_pool.go buildStoredAccountPatch).
func buildAccountTxPatch(ms *chain.MomentumStore, block *nom.AccountBlock, mutate func(as *chain.AccountStore)) *storage.Patch {
	overlay := storage.NewFlatOverlay(ms.GetAccountStore(block.Address).KVReader(), nil, nil)
	as := chain.NewAccountStoreOverlay(block.Address, overlay)
	mutate(as)
	for _, d := range block.DescendantBlocks {
		mustNoErr(as.SetFrontier(d))
	}
	mustNoErr(as.SetFrontier(block))
	return overlay.Changes()
}

// readKV lists every row of r in key order.
func readKV(r interface {
	NewIter(lower, upper []byte) (storage.KVIterator, error)
}) []ChainKVEntry {
	it := must(r.NewIter(nil, nil))
	entries := []ChainKVEntry{}
	for ok := it.First(); ok; ok = it.Next() {
		entries = append(entries, ChainKVEntry{KeyHex: toHex(it.Key()), ValueHex: toHex(it.Value())})
	}
	mustNoErr(it.Error())
	mustNoErr(it.Close())
	return entries
}

func hashKVEntries(entries []ChainKVEntry) string {
	var buf []byte
	for _, e := range entries {
		for _, b := range [][]byte{mustHex(e.KeyHex), mustHex(e.ValueHex)} {
			buf = binary.BigEndian.AppendUint32(buf, uint32(len(b)))
			buf = append(buf, b...)
		}
	}
	h := crypto.SHA3256(buf)
	return toHex(h[:])
}

// getBlockWhichReceives returns the header of the block that received sendHash, which v1
// keeps in the sender's mailbox.
func getBlockWhichReceives(ms *chain.MomentumStore, sendHash types.Hash) *types.AccountHeader {
	send := must(ms.GetAccountHeaderByHash(sendHash))
	if send == nil {
		return nil
	}
	return must(ms.GetAccountMailbox(send.Address).GetReceivingBlock(sendHash))
}

func chainToHeaderVec(h *types.AccountHeader) *ChainAccountHeaderVector {
	if h == nil {
		return nil
	}
	return &ChainAccountHeaderVector{
		Address: h.Address.String(),
		HashHex: toHex(h.Hash[:]),
		Height:  h.Height,
	}
}

// --- Section 1 generator ---

func generateAddAccountBlockTxScenario() AddAccountBlockTxScenario {
	alice := detChainAddr("chain-oracle-alice")
	bob := detChainAddr("chain-oracle-bob")
	pillar := types.PillarContract
	trackedAddrs := []types.Address{alice, bob, types.PlasmaContract, pillar}

	ms := newEmptyMomentumStore()

	m1 := makeDetMomentum(1, types.ZeroHash, 1700000000)
	m2 := makeDetMomentum(2, m1.Hash, 1700000010)

	var trackedBlocks []types.Hash
	var trackedSends []types.Hash

	snapshotStep := func(
		name string,
		setM *nom.Momentum,
		header types.AccountHeader,
		isNilPatch bool,
		accountPatch *storage.Patch,
		block *nom.AccountBlock,
	) AddAccountBlockTxStep {
		var setMHex string
		if setM != nil {
			setMHex = toHex(must(setM.SerializeProto()))
			mustNoErr(ms.SetFrontier(setM))
		}
		frontierBefore := must(ms.Identifier()).Height

		var patchDumpHex, patchHashHex string
		if !isNilPatch {
			patchDumpHex = toHex(accountPatch.Dump())
			h := accountPatch.PatchHash()
			patchHashHex = toHex(h[:])
		}

		// v1 replays whole blocks: a descendant listed in the momentum content is confirmed
		// with its parent and never applied on its own, so the empty-patch step is a no-op.
		var applyErr error
		if block != nil || isNilPatch {
			applyErr = ms.ApplyAccountBlockCommit(block, accountPatch, frontierBefore+1)
		}

		var blockHex string
		descHashes := []string{}
		if block != nil {
			blockHex = toHex(must(block.SerializeProto()))
			for _, d := range block.DescendantBlocks {
				descHashes = append(descHashes, toHex(d.Hash[:]))
			}
		}

		changes := ms.FullChanges()
		changesHash := changes.PatchHash()

		balances := make([]ChainBalanceCheck, 0, len(trackedAddrs))
		frontiers := make([]AccountFrontierCheck, 0, len(trackedAddrs))
		mailboxes := make([]MailboxCheck, 0, len(trackedAddrs))
		for _, addr := range trackedAddrs {
			accStore := ms.GetAccountStore(addr)
			balances = append(balances, ChainBalanceCheck{
				Address:               addr.String(),
				ZnnBalanceDec:         must(accStore.GetBalance(types.ZnnTokenStandard)).String(),
				QsrBalanceDec:         must(accStore.GetBalance(types.QsrTokenStandard)).String(),
				MomentumZnnBalanceDec: must(ms.GetZnnBalance(addr)).String(),
			})

			fr := must(accStore.Identifier())
			frontiers = append(frontiers, AccountFrontierCheck{
				Address: addr.String(),
				Height:  fr.Height,
				HashHex: toHex(fr.Hash[:]),
			})

			mb := ms.GetAccountMailbox(addr)
			unrec, _, err := mb.GetPendingHashes(0, 100)
			mustNoErr(err)
			unrecHex := make([]string, len(unrec))
			for i, h := range unrec {
				unrecHex[i] = toHex(h[:])
			}
			mailboxes = append(mailboxes, MailboxCheck{
				Address:             addr.String(),
				UnreceivedHashesHex: unrecHex,
				SequencerSize:       must(mb.SequencerNumInserted()),
				SequencerFront:      chainToHeaderVec(must(mb.SequencerFront(must(accStore.SequencerCursor())))),
			})
		}

		confChecks := make([]BlockConfirmationCheck, 0, len(trackedBlocks))
		for _, bh := range trackedBlocks {
			ch, _, err := ms.GetBlockConfirmationHeight(bh)
			mustNoErr(err)
			confChecks = append(confChecks, BlockConfirmationCheck{
				BlockHashHex: toHex(bh[:]),
				Height:       ch,
			})
		}

		recvChecks := make([]BlockReceiverCheck, 0, len(trackedSends))
		for _, sh := range trackedSends {
			var rHex *string
			if rb := getBlockWhichReceives(ms, sh); rb != nil {
				s := toHex(rb.Hash[:])
				rHex = &s
			}
			recvChecks = append(recvChecks, BlockReceiverCheck{
				SendHashHex:     toHex(sh[:]),
				ReceiverHashHex: rHex,
			})
		}

		return AddAccountBlockTxStep{
			Name:                          name,
			SetMomentumBeforeStepProtoHex: setMHex,
			MomentumFrontierHeightBefore:  frontierBefore,
			Header:                        *chainToHeaderVec(&header),
			IsNilPatch:                    isNilPatch,
			AccountPatchDumpHex:           patchDumpHex,
			AccountPatchHashHex:           patchHashHex,
			AccountBlockProtoHex:          blockHex,
			DescendantHashesHex:           descHashes,
			ExpectedError:                 errStr(applyErr),
			ChangesDumpHex:                toHex(changes.Dump()),
			ChangesHashHex:                toHex(changesHash[:]),
			StoreKVCount:                  len(readKV(ms.Overlay())),
			Balances:                      balances,
			ConfirmationHeights:           confChecks,
			Receivers:                     recvChecks,
			Mailboxes:                     mailboxes,
			AccountFrontiers:              frontiers,
		}
	}

	steps := []AddAccountBlockTxStep{}

	// Step 1: GenesisReceive for Alice (momentum frontier height 0 -> confirmation height 1)
	aliceGen := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeGenesisReceive,
		Address:              alice,
		PreviousHash:         types.ZeroHash,
		Height:               1,
		MomentumAcknowledged: types.ZeroHashHeight,
		Amount:               common.FromUint64(0),
	}
	aliceGen.Hash = aliceGen.ComputeHash()
	aliceGenPatch := buildAccountTxPatch(ms, aliceGen, func(as *chain.AccountStore) {
		mustNoErr(as.SetBalance(types.ZnnTokenStandard, common.FromUint64(1_000_000_000_000)))
		mustNoErr(as.SetBalance(types.QsrTokenStandard, common.FromUint64(500_000_000_000)))
		mustNoErr(as.AddChainPlasma(21000))
	})
	trackedBlocks = append(trackedBlocks, aliceGen.Hash)
	steps = append(steps, snapshotStep("genesis_receive_alice", nil, aliceGen.Header(), false, aliceGenPatch, aliceGen))

	// Step 2: Advance momentum to m1 (h=1); Alice sends 250_000_000_000 ZNN to Bob (confirmation height 2)
	aliceSendBob := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeUserSend,
		Address:              alice,
		ToAddress:            bob,
		TokenStandard:        types.ZnnTokenStandard,
		Amount:               common.FromUint64(250_000_000_000),
		PreviousHash:         aliceGen.Hash,
		Height:               2,
		MomentumAcknowledged: m1.Identifier(),
	}
	aliceSendBob.Hash = aliceSendBob.ComputeHash()
	aliceSendBobPatch := buildAccountTxPatch(ms, aliceSendBob, func(as *chain.AccountStore) {
		mustNoErr(as.SetBalance(types.ZnnTokenStandard, common.FromUint64(750_000_000_000)))
		mustNoErr(as.AddChainPlasma(21000))
	})
	trackedBlocks = append(trackedBlocks, aliceSendBob.Hash)
	trackedSends = append(trackedSends, aliceSendBob.Hash)
	steps = append(steps, snapshotStep("user_send_alice_to_bob", m1, aliceSendBob.Header(), false, aliceSendBobPatch, aliceSendBob))

	// Step 3: Alice sends 100_000_000_000 QSR to PlasmaContract (embedded -> SequencerPushBack!)
	aliceSendPlasma := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeUserSend,
		Address:              alice,
		ToAddress:            types.PlasmaContract,
		TokenStandard:        types.QsrTokenStandard,
		Amount:               common.FromUint64(100_000_000_000),
		PreviousHash:         aliceSendBob.Hash,
		Height:               3,
		MomentumAcknowledged: m1.Identifier(),
		Data:                 []byte{0xde, 0xad, 0xbe, 0xef},
	}
	aliceSendPlasma.Hash = aliceSendPlasma.ComputeHash()
	aliceSendPlasmaPatch := buildAccountTxPatch(ms, aliceSendPlasma, func(as *chain.AccountStore) {
		mustNoErr(as.SetBalance(types.QsrTokenStandard, common.FromUint64(400_000_000_000)))
		mustNoErr(as.AddChainPlasma(21000))
	})
	trackedBlocks = append(trackedBlocks, aliceSendPlasma.Hash)
	trackedSends = append(trackedSends, aliceSendPlasma.Hash)
	steps = append(steps, snapshotStep("user_send_alice_to_plasma_embedded", nil, aliceSendPlasma.Header(), false, aliceSendPlasmaPatch, aliceSendPlasma))

	// Step 4: Advance momentum to m2 (h=2); Bob receives Alice's send (confirmation height 3)
	bobRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeUserReceive,
		Address:              bob,
		FromBlockHash:        aliceSendBob.Hash,
		PreviousHash:         types.ZeroHash,
		Height:               1,
		MomentumAcknowledged: m2.Identifier(),
		Amount:               common.FromUint64(0),
	}
	bobRecv.Hash = bobRecv.ComputeHash()
	bobRecvPatch := buildAccountTxPatch(ms, bobRecv, func(as *chain.AccountStore) {
		mustNoErr(as.SetBalance(types.ZnnTokenStandard, common.FromUint64(250_000_000_000)))
		mustNoErr(as.MarkAsReceived(aliceSendBob.Hash))
		mustNoErr(as.AddChainPlasma(21000))
	})
	trackedBlocks = append(trackedBlocks, bobRecv.Hash)
	steps = append(steps, snapshotStep("user_receive_bob", m2, bobRecv.Header(), false, bobRecvPatch, bobRecv))

	// Step 5: PlasmaContract receives Alice's send with TWO ContractSend descendants:
	//   desc[0] (h=1) -> Bob (user)
	//   desc[1] (h=2) -> PillarContract (embedded -> triggers SequencerPushBack on PillarContract!)
	//   parent  (h=3) -> ContractReceive from aliceSendPlasma + SequencerPopFront on PlasmaContract!
	descToBob := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeContractSend,
		Address:              types.PlasmaContract,
		ToAddress:            bob,
		TokenStandard:        types.QsrTokenStandard,
		Amount:               common.FromUint64(50_000_000_000),
		PreviousHash:         types.ZeroHash,
		Height:               1,
		MomentumAcknowledged: m2.Identifier(),
		ChangesHash:          types.ZeroHash,
	}
	descToBob.Hash = descToBob.ComputeHash()

	descToPillar := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeContractSend,
		Address:              types.PlasmaContract,
		ToAddress:            pillar,
		TokenStandard:        types.QsrTokenStandard,
		Amount:               common.FromUint64(25_000_000_000),
		PreviousHash:         descToBob.Hash,
		Height:               2,
		MomentumAcknowledged: m2.Identifier(),
		ChangesHash:          types.ZeroHash,
	}
	descToPillar.Hash = descToPillar.ComputeHash()

	applyPlasmaReceive := func(as *chain.AccountStore) {
		mustNoErr(as.SetBalance(types.QsrTokenStandard, common.FromUint64(25_000_000_000)))
		key, value := plasma.FusedAmountKey(alice), common.FromUint64(25_000_000_000).ToBytes32()
		mustNoErr(as.SetStorage(key[:], value[:]))
		must(as.SequencerPopFront(ms.GetAccountMailbox(types.PlasmaContract)))
	}

	// The VM hashes the contract's state changes before the frontier keys are added.
	scratch := storage.NewFlatOverlay(ms.GetAccountStore(types.PlasmaContract).KVReader(), nil, nil)
	applyPlasmaReceive(chain.NewAccountStoreOverlay(types.PlasmaContract, scratch))

	plasmaRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeContractReceive,
		Address:              types.PlasmaContract,
		FromBlockHash:        aliceSendPlasma.Hash,
		PreviousHash:         descToPillar.Hash,
		Height:               3,
		MomentumAcknowledged: m2.Identifier(),
		Data:                 make([]byte, 8),
		Amount:               common.FromUint64(0),
		DescendantBlocks:     []*nom.AccountBlock{descToBob, descToPillar},
		ChangesHash:          chain.AccountChangesHash(scratch),
	}
	plasmaRecv.Hash = plasmaRecv.ComputeHash()

	plasmaRecvPatch := buildAccountTxPatch(ms, plasmaRecv, applyPlasmaReceive)
	trackedBlocks = append(trackedBlocks, plasmaRecv.Hash, descToBob.Hash, descToPillar.Hash)
	trackedSends = append(trackedSends, descToBob.Hash, descToPillar.Hash)
	steps = append(steps, snapshotStep("contract_receive_plasma_with_two_descendants", nil, plasmaRecv.Header(), false, plasmaRecvPatch, plasmaRecv))

	// Step 6: Empty patch (batched block skip -> returns nil, zero DB changes)
	batchedHeader := types.AccountHeader{
		Address:    alice,
		HashHeight: types.HashHeight{Hash: detChainHash("batched-block"), Height: 99},
	}
	steps = append(steps, snapshotStep("empty_patch_batched_skip", nil, batchedHeader, false, storage.NewPatch(), nil))

	// Step 7: Nil patch rejected with exact error, zero DB changes
	nilHeader := types.AccountHeader{
		Address:    bob,
		HashHeight: types.HashHeight{Hash: detChainHash("missing-patch-block"), Height: 42},
	}
	steps = append(steps, snapshotStep("nil_patch_rejected", nil, nilHeader, true, nil, nil))

	return AddAccountBlockTxScenario{
		Addresses: ChainTxAddresses{
			Alice:          alice.String(),
			Bob:            bob.String(),
			PlasmaContract: types.PlasmaContract.String(),
			PillarContract: pillar.String(),
		},
		Steps: steps,
	}
}

// --- Section 2 generator: ChainCache extraction, lifecycle and historical reads ---

func makeSporkData(id types.Hash, name, desc string, activated bool, enforcementHeight uint64) []byte {
	return must(chain.SporkRecord{
		ID:                id,
		Name:              name,
		Description:       desc,
		Activated:         activated,
		EnforcementHeight: enforcementHeight,
	}.EncodeABI())
}

// amountRow is the 32-byte value the ledger stores for balances and plasma counters.
func amountRow(v uint64) []byte {
	b := common.FromUint64(v).ToBytes32()
	return b[:]
}

func makeLedgerFusedKey(beneficiary types.Address) []byte {
	k := cache.NomBeneficiaryQsrKey(beneficiary)
	return k[:]
}

func makeLedgerSporkKey(sporkID types.Hash) []byte {
	k := cache.NomSporkKey(sporkID)
	return k[:]
}

func makeLedgerChainPlasmaKey(addr types.Address) []byte {
	k := cache.NomChainPlasmaKey(addr)
	return k[:]
}

// pruneTargets mirrors chain/momentum_pool.go extractAccountAcks: every user block prunes
// its sender's cache rows up to the momentum it acknowledges.
func pruneTargets(blocks []*nom.AccountBlock) []cache.AccountAck {
	var out []cache.AccountAck
	for _, b := range blocks {
		if types.IsEmbeddedAddress(b.Address) || b.MomentumAcknowledged.Height == 0 {
			continue
		}
		out = append(out, cache.AccountAck{Address: b.Address, AckHeight: b.MomentumAcknowledged.Height})
	}
	return out
}

func mustGetKV(r storage.KVReader, key []byte) ([]byte, bool) {
	raw, closer, err := r.Get(key)
	if err == storage.ErrNotFound {
		return nil, false
	}
	mustNoErr(err)
	defer closer.Close()
	return append([]byte(nil), raw...), true
}

// cachePatchAt reads back what the cache wrote at its frontier height: the rollback patch
// names every touched key, and the frontier holds the new value (tagged 0x01) or nothing.
func cachePatchAt(engine storage.KVEngine, height uint64) *storage.Patch {
	raw, ok := mustGetKV(engine, binary.BigEndian.AppendUint64([]byte{storage.PrefixRollback}, height))
	if !ok {
		panic(fmt.Sprintf("no cache rollback patch at height %d", height))
	}
	out := storage.NewPatch()
	for _, e := range must(storage.DecodePatch(raw)).Entries() {
		if v, live := mustGetKV(engine, append([]byte{storage.PrefixFrontier}, e.Key...)); live {
			out.Put(e.Key, v[1:])
		} else {
			out.Delete(e.Key)
		}
	}
	return out
}

// cacheRows lists the live cache rows with the 0x55 prefix and the 0x01 tag removed.
func cacheRows(engine storage.KVEngine) []ChainKVEntry {
	out := []ChainKVEntry{}
	for _, e := range readKV(engine) {
		if k := mustHex(e.KeyHex); k[0] == storage.PrefixFrontier {
			out = append(out, ChainKVEntry{KeyHex: toHex(k[1:]), ValueHex: toHex(mustHex(e.ValueHex)[1:])})
		}
	}
	return out
}

func generateCacheScenario() CacheScenarioVector {
	alice := detChainAddr("chain-cache-alice")
	bob := detChainAddr("chain-cache-bob")

	dpSpork := types.DynamicPlasmaSpork
	htlcSpork := types.HtlcSpork
	bridgeSpork := types.BridgeAndLiquiditySpork

	dummyBlock := func(addr types.Address, height uint64, ackHeight uint64) *nom.AccountBlock {
		ab := &nom.AccountBlock{
			Version:              1,
			ChainIdentifier:      100,
			BlockType:            nom.BlockTypeUserSend,
			Address:              addr,
			Height:               height,
			MomentumAcknowledged: types.HashHeight{Hash: detChainHash(fmt.Sprintf("ack-%d", ackHeight)), Height: ackHeight},
		}
		ab.Hash = ab.ComputeHash()
		return ab
	}

	type cacheMomentum struct {
		hash    types.Hash
		blocks  []*nom.AccountBlock
		changes *storage.Patch
	}

	// runExtractorCase commits base as momentums 1..len(base), pads the cache with empty
	// momentums up to momHeight-1 and extracts inputChanges at momHeight. v1 only accepts
	// consecutive heights, go-zenon's store took any.
	runExtractorCase := func(
		name string,
		base []cacheMomentum,
		momHeight uint64,
		momHash types.Hash,
		blocks []*nom.AccountBlock,
		inputChanges *storage.Patch,
	) CacheExtractorCase {
		engine := storage.NewMemEngine()
		cc := must(cache.NewChainCache(engine))
		defer cc.Close()

		baseHash, basePatchDump := types.ZeroHash, []byte(nil)
		for i, m := range base {
			mustNoErr(cc.AddWithPrunes(uint64(i+1), m.hash, m.changes, pruneTargets(m.blocks)))
			baseHash = m.hash
		}
		if len(base) > 0 {
			basePatch := storage.NewPatch()
			for _, e := range cacheRows(engine) {
				basePatch.Put(mustHex(e.KeyHex), mustHex(e.ValueHex))
			}
			basePatchDump = basePatch.Dump()
		}
		for h := cc.Height() + 1; h < momHeight; h++ {
			mustNoErr(cc.Add(h, detChainHash(fmt.Sprintf("ext-pad-%d", h)), nil))
		}

		mustNoErr(cc.AddWithPrunes(momHeight, momHash, inputChanges, pruneTargets(blocks)))
		outPatch := cachePatchAt(engine, momHeight)

		blocksHex := make([]string, len(blocks))
		for i, b := range blocks {
			blocksHex[i] = toHex(must(b.SerializeProto()))
		}
		inHash, outHash := inputChanges.PatchHash(), outPatch.PatchHash()
		return CacheExtractorCase{
			Name:                  name,
			BaseHeight:            uint64(len(base)),
			BaseHashHex:           toHex(baseHash[:]),
			BaseCommittedPatchHex: toHex(basePatchDump),
			MomentumHeight:        momHeight,
			MomentumHashHex:       toHex(momHash[:]),
			AccountBlocksProtoHex: blocksHex,
			InputChangesDumpHex:   toHex(inputChanges.Dump()),
			InputChangesHashHex:   toHex(inHash[:]),
			ExtractedPatchDumpHex: toHex(outPatch.Dump()),
			ExtractedPatchHashHex: toHex(outHash[:]),
		}
	}

	extractorCases := []CacheExtractorCase{}

	// Case 1: Put fused plasma, spork info, chain plasma + ignore unrelated keys
	p1 := storage.NewPatch()
	p1.Put(makeLedgerFusedKey(alice), amountRow(100_000_000_000))
	p1.Put(makeLedgerSporkKey(dpSpork), makeSporkData(dpSpork, "dynamic-plasma", "dp", true, 5))
	p1.Put(makeLedgerChainPlasmaKey(alice), amountRow(21000))
	// Unrelated keys the extractor must ignore: an account frontier-index row, a fused-amount
	// key under another contract, and an account header row.
	aliceStore, pillarStore := chain.AccountStorePrefix(alice), chain.AccountStorePrefix(types.PillarContract)
	aliceFused := plasma.FusedAmountKey(alice)
	p1.Put(append(append(aliceStore[:], 1), types.ZnnTokenStandard[:]...), amountRow(999))
	p1.Put(append(append(pillarStore[:], chain.PrefixAccountContractStorage), aliceFused[:]...), amountRow(777))
	p1.Put([]byte{0x09, 0xaa, 0xbb}, []byte{0x11, 0x22})
	extractorCases = append(extractorCases, runExtractorCase(
		"puts_fused_spork_chain_plasma_and_ignore_unrelated",
		nil, 2, detChainHash("ext-m2"),
		[]*nom.AccountBlock{dummyBlock(alice, 1, 1)},
		p1,
	))

	// Case 2: Delete fused plasma, spork info, chain plasma -> a present empty row, not a delete
	p2 := storage.NewPatch()
	p2.Delete(makeLedgerFusedKey(alice))
	p2.Delete(makeLedgerSporkKey(dpSpork))
	p2.Delete(makeLedgerChainPlasmaKey(alice))
	p2.Delete([]byte{0x09, 0xaa, 0xbb}) // unrelated delete ignored
	extractorCases = append(extractorCases, runExtractorCase(
		"deletes_emit_present_empty_value_not_tombstone",
		nil, 3, detChainHash("ext-m3"),
		[]*nom.AccountBlock{dummyBlock(alice, 1, 1)},
		p2,
	))

	// Case 3: Chain plasma unchanged deduplication (same value as cached -> skipped) vs changed value (kept)
	seed := storage.NewPatch()
	seed.Put(makeLedgerChainPlasmaKey(alice), amountRow(21000))
	seed.Put(makeLedgerChainPlasmaKey(bob), amountRow(42000))
	p3 := storage.NewPatch()
	p3.Put(makeLedgerChainPlasmaKey(alice), amountRow(21000)) // unchanged -> skipped
	p3.Put(makeLedgerChainPlasmaKey(bob), amountRow(63000))   // changed -> written
	extractorCases = append(extractorCases, runExtractorCase(
		"chain_plasma_unchanged_deduplicated",
		[]cacheMomentum{{detChainHash("ext-base-h1"), []*nom.AccountBlock{dummyBlock(alice, 1, 0)}, seed}},
		2, detChainHash("ext-m2-dedupe"),
		[]*nom.AccountBlock{dummyBlock(bob, 1, 1)},
		p3,
	))

	// Case 4: no account blocks. go-zenon returned early; v1 extracts whatever the patch holds.
	extractorCases = append(extractorCases, runExtractorCase(
		"empty_account_blocks_early_return",
		nil, 4, detChainHash("ext-m4-empty"),
		[]*nom.AccountBlock{},
		p1,
	))

	// Case 5: pruning deletes superseded entries <= acknowledged height for the sender only
	// (the newest one <= ack stays, a pure beneficiary is never pruned)
	base5 := []cacheMomentum{}
	for _, h := range []struct{ height, aFused, bFused, aChain uint64 }{
		{1, 100, 50, 21000},
		{2, 200, 75, 42000},
	} {
		in := storage.NewPatch()
		in.Put(makeLedgerFusedKey(alice), amountRow(h.aFused))
		in.Put(makeLedgerFusedKey(bob), amountRow(h.bFused))
		in.Put(makeLedgerChainPlasmaKey(alice), amountRow(h.aChain))
		base5 = append(base5, cacheMomentum{
			detChainHash(fmt.Sprintf("prune-h%d", h.height)),
			[]*nom.AccountBlock{dummyBlock(alice, h.height, 0)},
			in,
		})
	}
	p5 := storage.NewPatch()
	p5.Put(makeLedgerFusedKey(alice), amountRow(300))
	p5.Put(makeLedgerChainPlasmaKey(alice), amountRow(63000))
	extractorCases = append(extractorCases, runExtractorCase(
		"prune_superseded_entries_for_sender_not_pure_beneficiary",
		base5, 3, detChainHash("prune-h3"),
		[]*nom.AccountBlock{dummyBlock(alice, 3, 2)}, // acknowledges height 2 -> prunes alice h=1, keeps alice h=2 & bob h=1,2
		p5,
	))

	// --- Lifecycle on a real Pebble database: add / pop / 100-height rollback window /
	// historical reads / close ---
	lifeDir := must(os.MkdirTemp("", "go-oracle-cache-life-*"))
	defer os.RemoveAll(lifeDir)
	sharedCache := pebble.NewSharedCache(8 << 20)
	defer sharedCache.Unref()

	var engine storage.KVEngine
	var cc *cache.ChainCache
	open := func() {
		engine = pebble.AsKVEngine(must(pebble.Open(filepath.Join(lifeDir, "cache"), pebble.DefaultConfig(sharedCache))))
		cc = must(cache.NewChainCache(engine))
	}
	open()

	heightHash := func(h uint64) types.Hash {
		return detChainHash(fmt.Sprintf("cache-life-m-%d", h))
	}

	// sporkActive applies the rule of chain/momentum_store_sporks.go to the cached record.
	sporkActive := func(id types.Hash, height uint64) bool {
		raw, ok, err := cc.GetSporkRaw(id, height)
		mustNoErr(err)
		if !ok || height <= 1 {
			return false
		}
		rec := must(chain.DecodeSporkRecord(raw))
		return rec.Activated && rec.EnforcementHeight <= height
	}

	captureCheckpoint := func(includeFullEntries bool, queryHeights []uint64) *CacheCheckpointVector {
		frontierHash := cc.Hash()
		cp := &CacheCheckpointVector{
			FrontierHeight:  cc.Height(),
			FrontierHashHex: toHex(frontierHash[:]),
			RollbackHeights: []uint64{},
			RawDBEntries:    []ChainKVEntry{},
			StorageEntries:  []ChainKVEntry{},
			HistoricalReads: make([]CacheHistoricalReadCheck, 0, len(queryHeights)),
		}
		for _, qh := range queryHeights {
			qHash := heightHash(qh)
			read := CacheHistoricalReadCheck{QueryHeight: qh, QueryHashHex: toHex(qHash[:])}
			// v1 has no per-momentum store object: callers never read above the frontier.
			if qh > cc.Height() {
				read.StoreIsNil = true
			} else {
				read.AliceFusedDec = must(cc.GetBeneficiaryFusedQsr(alice, qh)).String()
				read.BobFusedDec = must(cc.GetBeneficiaryFusedQsr(bob, qh)).String()
				read.AliceChainPlasmaDec = must(cc.GetChainPlasma(alice, qh)).String()
				read.DynamicPlasmaActive = sporkActive(dpSpork, qh)
				read.HtlcActive = sporkActive(htlcSpork, qh)
				read.BridgeActive = sporkActive(bridgeSpork, qh)
			}
			cp.HistoricalReads = append(cp.HistoricalReads, read)
		}

		// Reopen first, so the dump only shows what reached the disk.
		mustNoErr(cc.Close())
		mustNoErr(engine.Close())
		open()
		raw := readKV(engine)
		for _, e := range raw {
			if k := mustHex(e.KeyHex); k[0] == storage.PrefixRollback {
				cp.RollbackHeights = append(cp.RollbackHeights, binary.BigEndian.Uint64(k[1:]))
			}
		}
		cp.RawDBCount = len(raw)
		cp.RawDBSHA3Hex = hashKVEntries(raw)
		if includeFullEntries {
			cp.RawDBEntries = raw
			cp.StorageEntries = cacheRows(engine)
		}
		return cp
	}

	ops := []CacheManagerOp{}

	doAdd := func(name string, h uint64, blocks []*nom.AccountBlock, changes *storage.Patch, checkpoint bool, fullEntries bool, queryHeights []uint64) {
		hash := heightHash(h)
		mustNoErr(cc.AddWithPrunes(h, hash, changes, pruneTargets(blocks)))
		op := CacheManagerOp{
			Name:         name,
			OpKind:       "add",
			Height:       h,
			HashHex:      toHex(hash[:]),
			PatchDumpHex: toHex(cachePatchAt(engine, h).Dump()),
		}
		if checkpoint {
			op.Checkpoint = captureCheckpoint(fullEntries, queryHeights)
		}
		ops = append(ops, op)
	}

	doPop := func(name string, checkpoint bool, fullEntries bool, queryHeights []uint64) {
		op := CacheManagerOp{Name: name, OpKind: "pop", ExpectedError: errStr(cc.Pop())}
		if checkpoint {
			op.Checkpoint = captureCheckpoint(fullEntries, queryHeights)
		}
		ops = append(ops, op)
	}

	// Height 1: fused(alice=1000, bob=500), chain_plasma(alice=21000),
	// DynamicPlasmaSpork activated with EnforcementHeight=1 (still inactive at height 1).
	in1 := storage.NewPatch()
	in1.Put(makeLedgerFusedKey(alice), amountRow(1000))
	in1.Put(makeLedgerFusedKey(bob), amountRow(500))
	in1.Put(makeLedgerChainPlasmaKey(alice), amountRow(21000))
	in1.Put(makeLedgerSporkKey(dpSpork), makeSporkData(dpSpork, "dynamic-plasma", "dp", true, 1))
	doAdd("add_h1_height1_spork_always_false", 1, []*nom.AccountBlock{dummyBlock(alice, 1, 0)}, in1, true, true, []uint64{1, 2})

	// Height 2: update alice fused=2500, delete bob fused (a present empty row),
	// update alice chain_plasma=42000, add unactivated HtlcSpork & BridgeSpork(EnforcementHeight=5).
	in2 := storage.NewPatch()
	in2.Put(makeLedgerFusedKey(alice), amountRow(2500))
	in2.Delete(makeLedgerFusedKey(bob))
	in2.Put(makeLedgerChainPlasmaKey(alice), amountRow(42000))
	in2.Put(makeLedgerSporkKey(htlcSpork), makeSporkData(htlcSpork, "htlc", "unactivated", false, 0))
	in2.Put(makeLedgerSporkKey(bridgeSpork), makeSporkData(bridgeSpork, "bridge", "enforces-at-5", true, 5))
	doAdd("add_h2_delete_bob_present_empty", 2, []*nom.AccountBlock{dummyBlock(bob, 1, 0)}, in2, true, true, []uint64{1, 2, 3})

	// Height 3: alice sends a block acknowledging height 2, which prunes alice's h=1 rows
	// physically while bob's empty h=2 row stays.
	blocks3 := []*nom.AccountBlock{dummyBlock(alice, 2, 2)}
	in3 := storage.NewPatch()
	in3.Put(makeLedgerFusedKey(alice), amountRow(3500))
	in3.Put(makeLedgerChainPlasmaKey(alice), amountRow(63000))
	doAdd("add_h3_prune_full_delete_0x55", 3, blocks3, in3, true, true, []uint64{1, 2, 3, 4})

	// Pop height 3: the rollback patch restores alice's pruned h=1 rows and removes h=3.
	doPop("pop_h3_restores_pruned_h1", true, true, []uint64{1, 2, 3})

	// Re-add height 3, then height 4 (bridge still false), then height 5 (bridge flips true).
	doAdd("readd_h3", 3, blocks3, in3, false, false, nil)
	bobChainPlasma := func(v uint64) *storage.Patch {
		p := storage.NewPatch()
		p.Put(makeLedgerChainPlasmaKey(bob), amountRow(v))
		return p
	}
	doAdd("add_h4_bridge_not_yet_active", 4, []*nom.AccountBlock{dummyBlock(bob, 2, 0)}, bobChainPlasma(10004), true, false, []uint64{4})
	doAdd("add_h5_bridge_becomes_active", 5, []*nom.AccountBlock{dummyBlock(bob, 3, 0)}, bobChainPlasma(10005), true, true, []uint64{1, 2, 4, 5})

	// Advance heights 6..=105 to test exact 100-height rollback retention (heights 1..=5 evicted).
	for h := uint64(6); h <= 105; h++ {
		needCP := h == 100 || h == 101 || h == 105
		var qh []uint64
		if needCP {
			qh = []uint64{5, h}
		}
		doAdd(fmt.Sprintf("add_h%d", h), h, nil, bobChainPlasma(10000+h), needCP, false, qh)
	}

	// Pop 100 times (height 105 down to height 5): every one must succeed.
	for i := 1; i <= 100; i++ {
		needCP := i == 100
		var qh []uint64
		if needCP {
			qh = []uint64{1, 2, 5, 6}
		}
		doPop(fmt.Sprintf("pop_retention_%03d", i), needCP, i == 100, qh)
	}

	// 101st pop (at height 5, whose rollback patch was evicted at height 105) must fail.
	doPop("pop_101st_evicted_fails", true, true, []uint64{5})

	// Close idempotency + post-close errors
	ops = append(ops,
		CacheManagerOp{Name: "stop_first", OpKind: "stop", ExpectedError: errStr(cc.Close())},
		CacheManagerOp{Name: "stop_second_idempotent", OpKind: "stop", ExpectedError: errStr(cc.Close())},
	)
	mustNoErr(engine.Close())
	h6 := heightHash(6)
	ops = append(ops,
		CacheManagerOp{
			Name:          "add_after_stop",
			OpKind:        "add",
			Height:        6,
			HashHex:       toHex(h6[:]),
			ExpectedError: errStr(cc.Add(6, h6, storage.NewPatch())),
		},
		CacheManagerOp{Name: "pop_after_stop", OpKind: "pop", ExpectedError: errStr(cc.Pop())},
		// The cache has no Compact of its own, its engine does.
		CacheManagerOp{Name: "compact_after_stop", OpKind: "compact", ExpectedError: errStr(engine.Compact(nil, nil))},
	)

	return CacheScenarioVector{
		Addresses: CacheAddresses{
			Alice:          alice.String(),
			Bob:            bob.String(),
			PlasmaContract: types.PlasmaContract.String(),
			SporkContract:  types.SporkContract.String(),
		},
		Sporks: CacheSporkIDs{
			DynamicPlasmaHex:      toHex(dpSpork[:]),
			HtlcHex:               toHex(htlcSpork[:]),
			BridgeAndLiquidityHex: toHex(bridgeSpork[:]),
		},
		ExtractorCases: extractorCases,
		ManagerLifecycle: CacheManagerLifecycleVector{
			RollbackCacheSize: int(cache.RollbackCacheSize),
			Ops:               ops,
		},
	}
}

// --- Section 3 generator: momentum ranges & GetMomentumBeforeTime ---

// momentumRange selects count momentums from height upwards or downwards. v1 has no such
// store method: rpc/api_ledger.go getMomentumsByHeight and getMomentumsByPage each walk
// ByHeight. The range rule, including its wrap-around for counts the RPC rejects, is
// therefore the generator's own; the momentums, the refusal of height 0 and the quiet end
// at a hole are v1's.
func momentumRange(ms *chain.MomentumStore, height uint64, higher bool, count uint64) ([]*nom.Momentum, error) {
	from, to := height, height+count
	if higher {
		if height < 1 && count > 0 {
			return nil, errors.New("height must be >= 1")
		}
	} else {
		from, to = 1, height+1
		if height+1 > count {
			from = height + 1 - count
		}
	}
	to = min(to, must(ms.Identifier()).Height+1)
	out := []*nom.Momentum{}
	for h := from; h < to; h++ {
		m, err := ms.ByHeight(h)
		if err != nil {
			return nil, err
		}
		if m == nil {
			break
		}
		out = append(out, m)
	}
	return out, nil
}

func generateMomentumQueries() MomentumQueriesVector {
	timestamps := []int64{
		1700000000, // h=1 (genesis)
		1700000010, // h=2 (+10s)
		1700000020, // h=3 (+10s)
		1700000030, // h=4 (+10s)
		1700000030, // h=5 (duplicate second)
		1700000030, // h=6 (3x duplicate second)
		1700000031, // h=7 (+1s)
		1700000040, // h=8 (+9s)
		1700000140, // h=9 (+100s large gap)
		1700000150, // h=10 (+10s)
		1700000160, // h=11 (+10s)
		1700000160, // h=12 (duplicate frontier second)
	}

	ms := newEmptyMomentumStore()
	chainMomentums := make([]ChainMomentumEntry, 0, len(timestamps))
	momentums := make([]*nom.Momentum, 0, len(timestamps))
	prevHash := types.ZeroHash
	for i, tsSec := range timestamps {
		h := uint64(i + 1)
		m := makeDetMomentum(h, prevHash, tsSec)
		mustNoErr(ms.SetFrontier(m))
		momentums = append(momentums, m)
		chainMomentums = append(chainMomentums, ChainMomentumEntry{
			Height:       h,
			HashHex:      toHex(m.Hash[:]),
			TimestampSec: tsSec,
			ProtoHex:     toHex(must(m.SerializeProto())),
		})
		prevHash = m.Hash
	}

	byHeightSpecs := []struct {
		name   string
		height uint64
		higher bool
		count  uint64
	}{
		{"higher_from_1_count_3", 1, true, 3},
		{"higher_from_10_count_10_clamped", 10, true, 10},
		{"higher_from_12_count_1", 12, true, 1},
		{"higher_from_13_past_frontier", 13, true, 5},
		{"higher_count_0", 5, true, 0},
		{"higher_from_0_count_3_missing_h0", 0, true, 3},
		{"lower_from_5_count_3", 5, false, 3},
		{"lower_from_3_count_10_clamped_to_1", 3, false, 10},
		{"lower_from_12_count_12", 12, false, 12},
		{"lower_from_15_count_5_above_frontier", 15, false, 5},
		{"lower_count_0", 5, false, 0},
		{"lower_from_0_count_1", 0, false, 1},
		{"higher_wraparound_2_u64max_minus_1", 2, true, math.MaxUint64 - 1},
		{"higher_wraparound_1_u64max", 1, true, math.MaxUint64},
		{"lower_wraparound_u64max_u64max", math.MaxUint64, false, math.MaxUint64},
		{"lower_wraparound_u64max_count_1", math.MaxUint64, false, 1},
	}

	byHeightCases := make([]GetMomentumsByHeightCase, 0, len(byHeightSpecs))
	for _, sp := range byHeightSpecs {
		got, err := momentumRange(ms, sp.height, sp.higher, sp.count)
		heights := []uint64{}
		hashes := []string{}
		for _, m := range got {
			heights = append(heights, m.Height)
			hashes = append(hashes, toHex(m.Hash[:]))
		}
		byHeightCases = append(byHeightCases, GetMomentumsByHeightCase{
			Name:              sp.name,
			Height:            sp.height,
			Higher:            sp.higher,
			Count:             sp.count,
			ExpectedHeights:   heights,
			ExpectedHashesHex: hashes,
			ExpectedError:     errStr(err),
		})
	}

	byHashSpecs := []struct {
		name   string
		hash   types.Hash
		higher bool
		count  uint64
	}{
		{"known_h5_higher_3", momentums[4].Hash, true, 3},
		{"known_h5_lower_3", momentums[4].Hash, false, 3},
		{"unknown_hash", detChainHash("unknown-momentum-hash"), true, 3},
	}
	byHashCases := make([]GetMomentumsByHashCase, 0, len(byHashSpecs))
	for _, sp := range byHashSpecs {
		var got []*nom.Momentum
		start, err := ms.ByHash(sp.hash)
		if err == nil && start != nil {
			got, err = momentumRange(ms, start.Height, sp.higher, sp.count)
		}
		heights := []uint64{}
		for _, m := range got {
			heights = append(heights, m.Height)
		}
		byHashCases = append(byHashCases, GetMomentumsByHashCase{
			Name:            sp.name,
			HashHex:         toHex(sp.hash[:]),
			Higher:          sp.higher,
			Count:           sp.count,
			ExpectedHeights: heights,
			ExpectedError:   errStr(err),
		})
	}

	// Hole below the frontier: v1 ends the list without an error, so expected_error stays empty.
	holeFrontier := makeDetMomentum(3, detChainHash("hole-prev-2"), 1700000020)
	holeMS := newEmptyMomentumStore()
	mustNoErr(holeMS.SetFrontier(holeFrontier))
	if got := must(momentumRange(holeMS, 1, true, 3)); len(got) != 0 {
		panic("momentums found below a hole")
	}

	// GetMomentumBeforeTime edge cases (sub-second, exact boundaries, duplicate seconds, gaps, frontier)
	beforeTimeSpecs := []struct {
		name string
		sec  int64
		nsec int64
	}{
		{"before_genesis", 1699999999, 0},
		{"before_genesis_999ms", 1699999999, 999_999_999},
		{"exact_genesis", 1700000000, 0},
		{"genesis_plus_1ns", 1700000000, 1},
		{"genesis_plus_500ms", 1700000000, 500_000_000},
		{"before_h2_by_1ns", 1700000009, 999_999_999},
		{"exact_h2", 1700000010, 0},
		{"h2_plus_1ns", 1700000010, 1},
		{"exact_dup_sec_h4_h5_h6", 1700000030, 0},
		{"dup_sec_h4_h5_h6_plus_1ns", 1700000030, 1},
		{"dup_sec_h4_h5_h6_plus_500ms", 1700000030, 500_000_000},
		{"exact_h7_plus1s", 1700000031, 0},
		{"h7_plus_500ms", 1700000031, 500_000_000},
		{"exact_h8", 1700000040, 0},
		{"mid_large_gap", 1700000090, 0},
		{"exact_after_large_gap_h9", 1700000140, 0},
		{"after_large_gap_h9_plus_1ns", 1700000140, 1},
		{"exact_frontier_dup_h11_h12", 1700000160, 0},
		{"frontier_plus_1ns", 1700000160, 1},
		{"frontier_plus_500ms", 1700000160, 500_000_000},
		{"way_after_frontier", 1800000000, 0},
	}

	beforeTimeCases := make([]GetMomentumBeforeTimeCase, 0, len(beforeTimeSpecs))
	for _, sp := range beforeTimeSpecs {
		// v1 asks in whole seconds; momentum timestamps are whole seconds too, so a query
		// inside a second equals one at the next second.
		sec := uint64(sp.sec)
		if sp.nsec > 0 {
			sec++
		}
		got, err := ms.GetMomentumBeforeTime(sec)
		var expH *uint64
		var expHash *string
		if got != nil {
			h := got.Height
			expH = &h
			hs := toHex(got.Hash[:])
			expHash = &hs
		}
		beforeTimeCases = append(beforeTimeCases, GetMomentumBeforeTimeCase{
			Name:            sp.name,
			QuerySec:        sp.sec,
			QueryNsec:       sp.nsec,
			ExpectedHeight:  expH,
			ExpectedHashHex: expHash,
			ExpectedError:   errStr(err),
		})
	}

	return MomentumQueriesVector{
		ChainMomentums: chainMomentums,
		ByHeightCases:  byHeightCases,
		ByHashCases:    byHashCases,
		HoleBelowFrontier: HoleBelowFrontierCase{
			FrontierMomentumProtoHex: toHex(must(holeFrontier.SerializeProto())),
			QueryHeight:              1,
			Higher:                   true,
			Count:                    3,
		},
		BeforeTimeCases: beforeTimeCases,
	}
}

func generateChain() *ChainVectors {
	return &ChainVectors{
		Meta:              makeMeta("chain"),
		AddAccountBlockTx: generateAddAccountBlockTxScenario(),
		CacheScenario:     generateCacheScenario(),
		MomentumQueries:   generateMomentumQueries(),
	}
}
