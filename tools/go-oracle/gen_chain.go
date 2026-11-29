package main

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"math"
	"math/big"
	"os"
	"path/filepath"
	"sort"
	"time"

	"github.com/syndtr/goleveldb/leveldb"
	"github.com/syndtr/goleveldb/leveldb/opt"

	"github.com/zenon-network/go-zenon/chain/account"
	"github.com/zenon-network/go-zenon/chain/cache"
	cachestorage "github.com/zenon-network/go-zenon/chain/cache/storage"
	"github.com/zenon-network/go-zenon/chain/momentum"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/chain/store"
	"github.com/zenon-network/go-zenon/common"
	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/db"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/vm/embedded/definition"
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
	Name                  string         `json:"name"`
	BaseHeight            uint64         `json:"base_height"`
	BaseHashHex           string         `json:"base_hash_hex"`
	BaseCommittedPatchHex string         `json:"base_committed_patch_hex"`
	MomentumHeight        uint64         `json:"momentum_height"`
	MomentumHashHex       string         `json:"momentum_hash_hex"`
	AccountBlocksProtoHex []string       `json:"account_blocks_proto_hex"`
	InputChangesDumpHex   string         `json:"input_changes_dump_hex"`
	InputChangesHashHex   string         `json:"input_changes_hash_hex"`
	ExtractedPatchDumpHex string         `json:"extracted_patch_dump_hex"`
	ExtractedPatchHashHex string         `json:"extracted_patch_hash_hex"`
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
	pub := crypto.Hash([]byte(label))
	return types.PubKeyToAddress(pub)
}

func detChainHash(label string) types.Hash {
	return types.NewHash([]byte(label))
}

func mustSerializeMomentum(m *nom.Momentum) []byte {
	b, err := m.Serialize()
	if err != nil {
		panic(fmt.Sprintf("momentum.Serialize: %v", err))
	}
	return b
}

func mustSerializeAccountBlock(ab *nom.AccountBlock) []byte {
	b, err := ab.Serialize()
	if err != nil {
		panic(fmt.Sprintf("accountBlock.Serialize: %v", err))
	}
	return b
}

func makeDetMomentum(height uint64, prevHash types.Hash, tsSec int64) *nom.Momentum {
	ts := time.Unix(tsSec, 0).UTC()
	m := &nom.Momentum{
		Version:         1,
		ChainIdentifier: 100,
		Height:          height,
		PreviousHash:    prevHash,
		TimestampUnix:   uint64(tsSec),
		Timestamp:       &ts,
		Content:         nom.MomentumContent{},
	}
	m.Hash = m.ComputeHash()
	return m
}

func buildAccountTxPatch(baseDB db.DB, block *nom.AccountBlock, mutate func(as store.Account)) db.Patch {
	snap := baseDB.Snapshot()
	as := account.NewAccountStore(block.Address, snap)
	mutate(as)
	stateChanges, err := snap.Changes()
	if err != nil {
		panic(fmt.Sprintf("snap.Changes: %v", err))
	}
	// Apply through real db.NewMemDBManager so GetCommits() ([descendants..., block])
	// and db.SetFrontier produce the exact canonical account patch used by account_pool.
	mgr := db.NewMemDBManager(baseDB)
	tx := &nom.AccountBlockTransaction{
		Block:   block,
		Changes: stateChanges,
	}
	if err := mgr.Add(tx); err != nil {
		panic(fmt.Sprintf("memdbManager.Add %s h=%d: %v", block.Address, block.Height, err))
	}
	patch := mgr.GetPatch(block.Identifier())
	if patch == nil {
		panic("memdbManager.GetPatch returned nil")
	}
	// Return fresh decoded patch so caller gets exact wire bytes.
	p, err := db.NewPatchFromDump(patch.Dump())
	if err != nil {
		panic(err)
	}
	return p
}

func countVisibleKV(d db.DB) int {
	it := d.NewIterator([]byte{})
	defer it.Release()
	n := 0
	for it.Next() {
		n++
	}
	if err := it.Error(); err != nil {
		panic(err)
	}
	return n
}

func dumpVisibleKV(d db.DB) []ChainKVEntry {
	entries := []ChainKVEntry{}
	it := d.NewIterator([]byte{})
	defer it.Release()
	for it.Next() {
		entries = append(entries, ChainKVEntry{
			KeyHex:   toHex(it.Key()),
			ValueHex: toHex(it.Value()),
		})
	}
	if err := it.Error(); err != nil {
		panic(err)
	}
	return entries
}

func hashKVEntries(entries []ChainKVEntry) string {
	var buf bytes.Buffer
	var lenBuf [4]byte
	for _, e := range entries {
		k := mustHex(e.KeyHex)
		v := mustHex(e.ValueHex)
		binary.BigEndian.PutUint32(lenBuf[:], uint32(len(k)))
		buf.Write(lenBuf[:])
		buf.Write(k)
		binary.BigEndian.PutUint32(lenBuf[:], uint32(len(v)))
		buf.Write(lenBuf[:])
		buf.Write(v)
	}
	return toHex(crypto.Hash(buf.Bytes()))
}

func dumpRawLevelDB(cachePath string) (entries []ChainKVEntry, rollbackHeights []uint64) {
	ldb, err := leveldb.OpenFile(cachePath, &opt.Options{ReadOnly: true})
	if err != nil {
		panic(fmt.Sprintf("leveldb.OpenFile(%s): %v", cachePath, err))
	}
	defer ldb.Close()

	entries = []ChainKVEntry{}
	rollbackHeights = []uint64{}
	it := ldb.NewIterator(nil, nil)
	defer it.Release()
	for it.Next() {
		k := append([]byte(nil), it.Key()...)
		v := append([]byte(nil), it.Value()...)
		entries = append(entries, ChainKVEntry{
			KeyHex:   toHex(k),
			ValueHex: toHex(v),
		})
		if len(k) == 9 && k[0] == 0x77 {
			rollbackHeights = append(rollbackHeights, common.BytesToUint64(k[1:]))
		}
	}
	if err := it.Error(); err != nil {
		panic(err)
	}
	sort.Slice(rollbackHeights, func(i, j int) bool { return rollbackHeights[i] < rollbackHeights[j] })
	return entries, rollbackHeights
}

func chainToHeaderVec(h *types.AccountHeader) *ChainAccountHeaderVector {
	if h == nil {
		return nil
	}
	return &ChainAccountHeaderVector{
		Address: h.Address.String(),
		HashHex: toHex(h.Hash.Bytes()),
		Height:  h.Height,
	}
}

// --- Section 1 generator ---

func generateAddAccountBlockTxScenario() AddAccountBlockTxScenario {
	alice := detChainAddr("chain-oracle-alice")
	bob := detChainAddr("chain-oracle-bob")
	plasma := types.PlasmaContract
	pillar := types.PillarContract
	trackedAddrs := []types.Address{alice, bob, plasma, pillar}

	memDB := db.NewMemDB()
	ms := momentum.NewStore(nil, memDB)

	m1 := makeDetMomentum(1, types.ZeroHash, 1700000000)
	m2 := makeDetMomentum(2, m1.Hash, 1700000010)

	var trackedBlocks []types.Hash
	var trackedSends []types.Hash

	snapshotStep := func(
		name string,
		setM *nom.Momentum,
		header types.AccountHeader,
		isNilPatch bool,
		accountPatch db.Patch,
		block *nom.AccountBlock,
	) AddAccountBlockTxStep {
		var setMHex string
		if setM != nil {
			mBytes := mustSerializeMomentum(setM)
			if err := db.SetFrontier(memDB, setM.Identifier(), mBytes); err != nil {
				panic(err)
			}
			setMHex = toHex(mBytes)
		}
		frontierBefore := ms.Identifier().Height

		var patchDumpHex, patchHashHex string
		var callPatch db.Patch
		if !isNilPatch {
			dump := accountPatch.Dump()
			patchDumpHex = toHex(dump)
			patchHashHex = toHex(db.PatchHash(accountPatch).Bytes())
			var err error
			callPatch, err = db.NewPatchFromDump(dump)
			if err != nil {
				panic(err)
			}
		}

		applyErr := ms.AddAccountBlockTransaction(header, callPatch)

		var blockHex string
		descHashes := []string{}
		if block != nil {
			blockHex = toHex(mustSerializeAccountBlock(block))
			for _, d := range block.DescendantBlocks {
				descHashes = append(descHashes, toHex(d.Hash.Bytes()))
			}
		}

		changes, err := memDB.Changes()
		if err != nil {
			panic(err)
		}

		// Read momentum ZNN balance cache directly via prefix 0x05 (momentum.accountZNNBalancePrefix = 5)
		// and account balances via ms.GetAccountStore(addr).
		balances := make([]ChainBalanceCheck, 0, len(trackedAddrs))
		frontiers := make([]AccountFrontierCheck, 0, len(trackedAddrs))
		mailboxes := make([]MailboxCheck, 0, len(trackedAddrs))
		for _, addr := range trackedAddrs {
			accStore := ms.GetAccountStore(addr)
			znnBal, err := accStore.GetBalance(types.ZnnTokenStandard)
			if err != nil {
				panic(err)
			}
			qsrBal, err := accStore.GetBalance(types.QsrTokenStandard)
			if err != nil {
				panic(err)
			}
			// Momentum ZNN balance cache key: prefix byte 8 (momentum.accountZNNBalancePrefix) || address(20B)
			momZnnRaw, err := memDB.Get(common.JoinBytes([]byte{8}, addr.Bytes()))
			momZnn := big.NewInt(0)
			if err == nil {
				momZnn = common.BytesToBigInt(momZnnRaw)
			} else if err != leveldb.ErrNotFound {
				panic(err)
			}
			balances = append(balances, ChainBalanceCheck{
				Address:               addr.String(),
				ZnnBalanceDec:         znnBal.String(),
				QsrBalanceDec:         qsrBal.String(),
				MomentumZnnBalanceDec: momZnn.String(),
			})

			fr, err := accStore.Frontier()
			if err != nil {
				panic(err)
			}
			frHeight := uint64(0)
			frHash := types.ZeroHash
			if fr != nil {
				frHeight = fr.Height
				frHash = fr.Hash
			}
			frontiers = append(frontiers, AccountFrontierCheck{
				Address: addr.String(),
				Height:  frHeight,
				HashHex: toHex(frHash.Bytes()),
			})

			mb := ms.GetAccountMailbox(addr)
			unrec, err := mb.GetUnreceivedAccountBlockHashes(100)
			if err != nil {
				panic(err)
			}
			unrecHex := make([]string, len(unrec))
			for i, h := range unrec {
				unrecHex[i] = toHex(h.Bytes())
			}
			seqSize, err := mb.SequencerSize()
			if err != nil {
				panic(err)
			}
			seqFront, err := accStore.SequencerFront(mb)
			if err != nil {
				panic(err)
			}
			mailboxes = append(mailboxes, MailboxCheck{
				Address:             addr.String(),
				UnreceivedHashesHex: unrecHex,
				SequencerSize:       seqSize,
				SequencerFront:      chainToHeaderVec(seqFront),
			})
		}

		confChecks := make([]BlockConfirmationCheck, 0, len(trackedBlocks))
		for _, bh := range trackedBlocks {
			ch, err := ms.GetBlockConfirmationHeight(bh)
			if err != nil {
				panic(err)
			}
			confChecks = append(confChecks, BlockConfirmationCheck{
				BlockHashHex: toHex(bh.Bytes()),
				Height:       ch,
			})
		}

		recvChecks := make([]BlockReceiverCheck, 0, len(trackedSends))
		for _, sh := range trackedSends {
			rb, err := ms.GetBlockWhichReceives(sh)
			if err != nil {
				panic(err)
			}
			var rHex *string
			if rb != nil {
				s := toHex(rb.Hash.Bytes())
				rHex = &s
			}
			recvChecks = append(recvChecks, BlockReceiverCheck{
				SendHashHex:     toHex(sh.Bytes()),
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
			ChangesHashHex:                toHex(db.PatchHash(changes).Bytes()),
			StoreKVCount:                  countVisibleKV(memDB),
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
		Amount:               big.NewInt(0),
	}
	aliceGen.Hash = aliceGen.ComputeHash()
	aliceGenPatch := buildAccountTxPatch(ms.GetAccountDB(alice), aliceGen, func(as store.Account) {
		common.DealWithErr(as.SetBalance(types.ZnnTokenStandard, big.NewInt(1_000_000_000_000)))
		common.DealWithErr(as.SetBalance(types.QsrTokenStandard, big.NewInt(500_000_000_000)))
		common.DealWithErr(as.AddChainPlasma(21000))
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
		Amount:               big.NewInt(250_000_000_000),
		PreviousHash:         aliceGen.Hash,
		Height:               2,
		MomentumAcknowledged: m1.Identifier(),
	}
	aliceSendBob.Hash = aliceSendBob.ComputeHash()
	aliceSendBobPatch := buildAccountTxPatch(ms.GetAccountDB(alice), aliceSendBob, func(as store.Account) {
		common.DealWithErr(as.SetBalance(types.ZnnTokenStandard, big.NewInt(750_000_000_000)))
		common.DealWithErr(as.AddChainPlasma(21000))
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
		ToAddress:            plasma,
		TokenStandard:        types.QsrTokenStandard,
		Amount:               big.NewInt(100_000_000_000),
		PreviousHash:         aliceSendBob.Hash,
		Height:               3,
		MomentumAcknowledged: m1.Identifier(),
		Data:                 []byte{0xde, 0xad, 0xbe, 0xef},
	}
	aliceSendPlasma.Hash = aliceSendPlasma.ComputeHash()
	aliceSendPlasmaPatch := buildAccountTxPatch(ms.GetAccountDB(alice), aliceSendPlasma, func(as store.Account) {
		common.DealWithErr(as.SetBalance(types.QsrTokenStandard, big.NewInt(400_000_000_000)))
		common.DealWithErr(as.AddChainPlasma(21000))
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
		Amount:               big.NewInt(0),
	}
	bobRecv.Hash = bobRecv.ComputeHash()
	bobRecvPatch := buildAccountTxPatch(ms.GetAccountDB(bob), bobRecv, func(as store.Account) {
		common.DealWithErr(as.SetBalance(types.ZnnTokenStandard, big.NewInt(250_000_000_000)))
		common.DealWithErr(as.MarkAsReceived(aliceSendBob.Hash))
		common.DealWithErr(as.AddChainPlasma(21000))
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
		Address:              plasma,
		ToAddress:            bob,
		TokenStandard:        types.QsrTokenStandard,
		Amount:               big.NewInt(50_000_000_000),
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
		Address:              plasma,
		ToAddress:            pillar,
		TokenStandard:        types.QsrTokenStandard,
		Amount:               big.NewInt(25_000_000_000),
		PreviousHash:         descToBob.Hash,
		Height:               2,
		MomentumAcknowledged: m2.Identifier(),
		ChangesHash:          types.ZeroHash,
	}
	descToPillar.Hash = descToPillar.ComputeHash()

	// Precompute plasma storage changes hash exactly as VM does
	plasmaSnap := ms.GetAccountDB(plasma).Snapshot()
	plasmaAccScratch := account.NewAccountStore(plasma, plasmaSnap)
	common.DealWithErr(plasmaAccScratch.SetBalance(types.QsrTokenStandard, big.NewInt(25_000_000_000)))
	common.DealWithErr((&definition.FusedAmount{Beneficiary: alice, Amount: big.NewInt(25_000_000_000)}).Save(plasmaAccScratch.Storage()))
	plasmaAccScratch.SequencerPopFront()
	plasmaStateChanges, err := plasmaSnap.Changes()
	if err != nil {
		panic(err)
	}

	plasmaRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      100,
		BlockType:            nom.BlockTypeContractReceive,
		Address:              plasma,
		FromBlockHash:        aliceSendPlasma.Hash,
		PreviousHash:         descToPillar.Hash,
		Height:               3,
		MomentumAcknowledged: m2.Identifier(),
		Data:                 common.Uint64ToBytes(0),
		Amount:               big.NewInt(0),
		DescendantBlocks:     []*nom.AccountBlock{descToBob, descToPillar},
		ChangesHash:          db.PatchHash(plasmaStateChanges),
	}
	plasmaRecv.Hash = plasmaRecv.ComputeHash()

	plasmaRecvPatch := buildAccountTxPatch(ms.GetAccountDB(plasma), plasmaRecv, func(as store.Account) {
		common.DealWithErr(as.SetBalance(types.QsrTokenStandard, big.NewInt(25_000_000_000)))
		common.DealWithErr((&definition.FusedAmount{Beneficiary: alice, Amount: big.NewInt(25_000_000_000)}).Save(as.Storage()))
		as.SequencerPopFront()
	})
	trackedBlocks = append(trackedBlocks, plasmaRecv.Hash, descToBob.Hash, descToPillar.Hash)
	trackedSends = append(trackedSends, descToBob.Hash, descToPillar.Hash)
	steps = append(steps, snapshotStep("contract_receive_plasma_with_two_descendants", nil, plasmaRecv.Header(), false, plasmaRecvPatch, plasmaRecv))

	// Step 6: Empty patch (batched block skip -> returns nil, zero DB changes)
	batchedHeader := types.AccountHeader{
		Address:    alice,
		HashHeight: types.HashHeight{Hash: detChainHash("batched-block"), Height: 99},
	}
	steps = append(steps, snapshotStep("empty_patch_batched_skip", nil, batchedHeader, false, db.NewPatch(), nil))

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
			PlasmaContract: plasma.String(),
			PillarContract: pillar.String(),
		},
		Steps: steps,
	}
}

// --- Section 2 generator: CacheExtractor, CacheDbManager, CacheStore ---

func makeSporkData(id types.Hash, name, desc string, activated bool, enforcementHeight uint64) []byte {
	s := &definition.Spork{
		Id:                id,
		Name:              name,
		Description:       desc,
		Activated:         activated,
		EnforcementHeight: enforcementHeight,
	}
	return s.Data()
}

func makeFusedValue(amount *big.Int) []byte {
	m := db.NewMemDB()
	common.DealWithErr((&definition.FusedAmount{Beneficiary: types.ZeroAddress, Amount: amount}).Save(m))
	v, err := m.Get(common.JoinBytes(definition.FusedAmountKeyPrefix, types.ZeroAddress.Bytes()))
	if err != nil {
		panic(err)
	}
	return v
}

func makeLedgerFusedKey(beneficiary types.Address) []byte {
	return common.JoinBytes(momentum.AccountStorePrefix, types.PlasmaContract.Bytes(), account.StorageKeyPrefix, definition.FusedAmountKeyPrefix, beneficiary.Bytes())
}

func makeLedgerSporkKey(sporkID types.Hash) []byte {
	return common.JoinBytes(momentum.AccountStorePrefix, types.SporkContract.Bytes(), account.StorageKeyPrefix, []byte{definition.SporkInfoPrefix}, sporkID.Bytes())
}

func makeLedgerChainPlasmaKey(addr types.Address) []byte {
	return common.JoinBytes(momentum.AccountStorePrefix, addr.Bytes(), account.ChainPlasmaKey)
}

func generateCacheScenario() CacheScenarioVector {
	alice := detChainAddr("chain-cache-alice")
	bob := detChainAddr("chain-cache-bob")

	dpSpork := types.DynamicPlasmaSpork
	htlcSpork := types.HtlcSpork
	bridgeSpork := types.BridgeAndLiquiditySpork

	// Helper to run an isolated CacheStore.ApplyMomentum extractor test case
	runExtractorCase := func(
		name string,
		baseHeight uint64,
		baseHash types.Hash,
		baseCommittedPatch db.Patch,
		momHeight uint64,
		momHash types.Hash,
		blocks []*nom.AccountBlock,
		inputChanges db.Patch,
	) CacheExtractorCase {
		dir, err := os.MkdirTemp("", "go-oracle-cache-ext-*")
		if err != nil {
			panic(err)
		}
		defer os.RemoveAll(dir)

		mgr, err := cachestorage.NewCacheDBManager(dir)
		if err != nil {
			panic(err)
		}
		defer mgr.Stop()

		var basePatchDump []byte
		if baseHeight > 0 {
			basePatchDump = baseCommittedPatch.Dump()
			pClone, err := db.NewPatchFromDump(basePatchDump)
			if err != nil {
				panic(err)
			}
			if err := mgr.Add(types.HashHeight{Hash: baseHash, Height: baseHeight}, pClone); err != nil {
				panic(err)
			}
		}

		cs := cache.NewCacheStore(types.HashHeight{Hash: baseHash, Height: baseHeight}, mgr)
		if cs == nil {
			panic("NewCacheStore returned nil")
		}
		m := &nom.Momentum{
			Version:         1,
			ChainIdentifier: 100,
			Height:          momHeight,
			Hash:            momHash,
		}
		detailed := &nom.DetailedMomentum{
			Momentum:      m,
			AccountBlocks: blocks,
		}
		inDump := inputChanges.Dump()
		inPatchClone, err := db.NewPatchFromDump(inDump)
		if err != nil {
			panic(err)
		}
		if err := cs.ApplyMomentum(detailed, inPatchClone); err != nil {
			panic(fmt.Sprintf("ApplyMomentum %s: %v", name, err))
		}
		outPatch, err := cs.Changes()
		if err != nil {
			panic(err)
		}
		blocksHex := make([]string, len(blocks))
		for i, b := range blocks {
			blocksHex[i] = toHex(mustSerializeAccountBlock(b))
		}
		return CacheExtractorCase{
			Name:                  name,
			BaseHeight:            baseHeight,
			BaseHashHex:           toHex(baseHash.Bytes()),
			BaseCommittedPatchHex: toHex(basePatchDump),
			MomentumHeight:        momHeight,
			MomentumHashHex:       toHex(momHash.Bytes()),
			AccountBlocksProtoHex: blocksHex,
			InputChangesDumpHex:   toHex(inDump),
			InputChangesHashHex:   toHex(db.PatchHash(inputChanges).Bytes()),
			ExtractedPatchDumpHex: toHex(outPatch.Dump()),
			ExtractedPatchHashHex: toHex(db.PatchHash(outPatch).Bytes()),
		}
	}

	dummyBlock := func(addr types.Address, height uint64, ackHeight uint64) *nom.AccountBlock {
		ab := &nom.AccountBlock{
			Version:              1,
			ChainIdentifier:      100,
			BlockType:            nom.BlockTypeUserSend,
			Address:              addr,
			Height:               height,
			MomentumAcknowledged: types.HashHeight{Hash: detChainHash(fmt.Sprintf("ack-%d", ackHeight)), Height: ackHeight},
			Amount:               big.NewInt(0),
		}
		ab.Hash = ab.ComputeHash()
		return ab
	}

	extractorCases := []CacheExtractorCase{}

	// Case 1: Put fused plasma, spork info, chain plasma + ignore unrelated keys
	p1 := db.NewPatch()
	p1.Put(makeLedgerFusedKey(alice), makeFusedValue(big.NewInt(100_000_000_000)))
	p1.Put(makeLedgerSporkKey(dpSpork.SporkId), makeSporkData(dpSpork.SporkId, "dynamic-plasma", "dp", true, 5))
	p1.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(21000)))
	// Unrelated keys that CacheExtractor must ignore:
	p1.Put(common.JoinBytes(momentum.AccountStorePrefix, alice.Bytes(), []byte{1}, types.ZnnTokenStandard.Bytes()), common.BigIntToBytes(big.NewInt(999)))
	p1.Put(common.JoinBytes(momentum.AccountStorePrefix, types.PillarContract.Bytes(), account.StorageKeyPrefix, definition.FusedAmountKeyPrefix, alice.Bytes()), makeFusedValue(big.NewInt(777)))
	p1.Put([]byte{0x09, 0xaa, 0xbb}, []byte{0x11, 0x22})
	extractorCases = append(extractorCases, runExtractorCase(
		"puts_fused_spork_chain_plasma_and_ignore_unrelated",
		0, types.ZeroHash, db.NewPatch(),
		2, detChainHash("ext-m2"),
		[]*nom.AccountBlock{dummyBlock(alice, 1, 1)},
		p1,
	))

	// Case 2: Delete fused plasma, spork info, chain plasma -> MUST emit Put(cacheKey, []) (present empty, NOT Delete!)
	p2 := db.NewPatch()
	p2.Delete(makeLedgerFusedKey(alice))
	p2.Delete(makeLedgerSporkKey(dpSpork.SporkId))
	p2.Delete(makeLedgerChainPlasmaKey(alice))
	p2.Delete([]byte{0x09, 0xaa, 0xbb}) // unrelated delete ignored
	extractorCases = append(extractorCases, runExtractorCase(
		"deletes_emit_present_empty_value_not_tombstone",
		0, types.ZeroHash, db.NewPatch(),
		3, detChainHash("ext-m3"),
		[]*nom.AccountBlock{dummyBlock(alice, 1, 1)},
		p2,
	))

	// Case 3: Chain plasma unchanged deduplication (Put same value as cached -> skipped!) vs changed value (kept!)
	baseP3 := db.NewPatch()
	// Pre-populate alice chain plasma = 21000 at height 1 via extractor on height 1
	{
		tmpDir, _ := os.MkdirTemp("", "go-oracle-ext-seed-*")
		tmpMgr, _ := cachestorage.NewCacheDBManager(tmpDir)
		tmpCS := cache.NewCacheStore(types.ZeroHashHeight, tmpMgr)
		seedIn := db.NewPatch()
		seedIn.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(21000)))
		seedIn.Put(makeLedgerChainPlasmaKey(bob), common.BigIntToBytes(big.NewInt(42000)))
		common.DealWithErr(tmpCS.ApplyMomentum(&nom.DetailedMomentum{
			Momentum:      &nom.Momentum{Height: 1, Hash: detChainHash("seed-h1")},
			AccountBlocks: []*nom.AccountBlock{dummyBlock(alice, 1, 0)},
		}, seedIn))
		baseP3, _ = tmpCS.Changes()
		_ = tmpMgr.Stop()
		_ = os.RemoveAll(tmpDir)
	}
	p3 := db.NewPatch()
	p3.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(21000))) // unchanged -> skipped!
	p3.Put(makeLedgerChainPlasmaKey(bob), common.BigIntToBytes(big.NewInt(63000)))   // changed -> written!
	extractorCases = append(extractorCases, runExtractorCase(
		"chain_plasma_unchanged_deduplicated",
		1, detChainHash("ext-base-h1"), baseP3,
		2, detChainHash("ext-m2-dedupe"),
		[]*nom.AccountBlock{dummyBlock(bob, 1, 1)},
		p3,
	))

	// Case 4: Empty AccountBlocks early return (ignores non-empty changes)
	extractorCases = append(extractorCases, runExtractorCase(
		"empty_account_blocks_early_return",
		0, types.ZeroHash, db.NewPatch(),
		4, detChainHash("ext-m4-empty"),
		[]*nom.AccountBlock{},
		p1,
	))

	// Case 5: pruneAccountCache deletes superseded entries <= acknowledged height for sender ONLY (retaining newest <= ack, never pruning pure beneficiary bob!)
	var baseP5 db.Patch
	{
		tmpDir, _ := os.MkdirTemp("", "go-oracle-ext-prune-*")
		tmpMgr, _ := cachestorage.NewCacheDBManager(tmpDir)
		// Commit height 1 and height 2 into tmpMgr, then capture combined storage patch at height 2.
		for _, h := range []struct {
			height uint64
			aFused int64
			bFused int64
			aChain int64
		}{
			{1, 100, 50, 21000},
			{2, 200, 75, 42000},
		} {
			curF := cachestorage.GetFrontierIdentifier(tmpMgr.DB())
			cs := cache.NewCacheStore(curF, tmpMgr)
			in := db.NewPatch()
			in.Put(makeLedgerFusedKey(alice), makeFusedValue(big.NewInt(h.aFused)))
			in.Put(makeLedgerFusedKey(bob), makeFusedValue(big.NewInt(h.bFused)))
			in.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(h.aChain)))
			common.DealWithErr(cs.ApplyMomentum(&nom.DetailedMomentum{
				Momentum:      &nom.Momentum{Height: h.height, Hash: detChainHash(fmt.Sprintf("prune-h%d", h.height))},
				AccountBlocks: []*nom.AccountBlock{dummyBlock(alice, h.height, 0)},
			}, in))
			ch, _ := cs.Changes()
			common.DealWithErr(tmpMgr.Add(types.HashHeight{Hash: detChainHash(fmt.Sprintf("prune-h%d", h.height)), Height: h.height}, ch))
		}
		// Copy all logical entries except frontier key into baseP5
		baseP5 = db.NewPatch()
		it := tmpMgr.DB().NewIterator([]byte{})
		for it.Next() {
			k := it.Key()
			// Skip frontierIdentifierKey ([]byte{1})
			if len(k) == 1 && k[0] == 1 {
				continue
			}
			baseP5.Put(k, it.Value())
		}
		it.Release()
		_ = tmpMgr.Stop()
		_ = os.RemoveAll(tmpDir)
	}
	p5 := db.NewPatch()
	p5.Put(makeLedgerFusedKey(alice), makeFusedValue(big.NewInt(300)))
	p5.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(63000)))
	extractorCases = append(extractorCases, runExtractorCase(
		"prune_superseded_entries_for_sender_not_pure_beneficiary",
		2, detChainHash("prune-h2"), baseP5,
		3, detChainHash("prune-h3"),
		[]*nom.AccountBlock{dummyBlock(alice, 3, 2)}, // alice acknowledges height 2 -> prunes alice h=1, keeps alice h=2 & bob h=1,2!
		p5,
	))

	// --- CacheDbManager full lifecycle (Add / Pop / 0x55 full-delete / 0x77 100-height rollback / historical CacheStore reads / Stop) ---
	lifeDir, err := os.MkdirTemp("", "go-oracle-cache-life-*")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(lifeDir)
	cachePath := filepath.Join(lifeDir, "cache")

	mgr, err := cachestorage.NewCacheDBManager(lifeDir)
	if err != nil {
		panic(err)
	}

	heightHash := func(h uint64) types.Hash {
		return detChainHash(fmt.Sprintf("cache-life-m-%d", h))
	}

	captureCheckpoint := func(includeFullEntries bool, queryHeights []uint64) *CacheCheckpointVector {
		frontier := cachestorage.GetFrontierIdentifier(mgr.DB())
		var storageEntries []ChainKVEntry
		if includeFullEntries {
			storageEntries = dumpVisibleKV(mgr.DB())
		} else {
			storageEntries = []ChainKVEntry{}
		}

		reads := make([]CacheHistoricalReadCheck, 0, len(queryHeights))
		for _, qh := range queryHeights {
			qHash := heightHash(qh)
			cs := cache.NewCacheStore(types.HashHeight{Hash: qHash, Height: qh}, mgr)
			if cs == nil {
				reads = append(reads, CacheHistoricalReadCheck{
					QueryHeight:  qh,
					QueryHashHex: toHex(qHash.Bytes()),
					StoreIsNil:   true,
				})
				continue
			}
			aFused, err := cs.GetStakeBeneficialAmount(alice)
			if err != nil {
				panic(err)
			}
			bFused, err := cs.GetStakeBeneficialAmount(bob)
			if err != nil {
				panic(err)
			}
			aChain, err := cs.GetChainPlasma(alice)
			if err != nil {
				panic(err)
			}
			dpAct, err := cs.IsSporkActive(dpSpork)
			if err != nil {
				panic(err)
			}
			htlcAct, err := cs.IsSporkActive(htlcSpork)
			if err != nil {
				panic(err)
			}
			brAct, err := cs.IsSporkActive(bridgeSpork)
			if err != nil {
				panic(err)
			}
			reads = append(reads, CacheHistoricalReadCheck{
				QueryHeight:         qh,
				QueryHashHex:        toHex(qHash.Bytes()),
				StoreIsNil:          false,
				AliceFusedDec:       aFused.String(),
				BobFusedDec:         bFused.String(),
				AliceChainPlasmaDec: aChain.String(),
				DynamicPlasmaActive: dpAct,
				HtlcActive:          htlcAct,
				BridgeActive:        brAct,
			})
		}

		// Close, read raw LevelDB (0x55 + 0x77), reopen so raw dump is 100% flushed & exact.
		if err := mgr.Stop(); err != nil {
			panic(err)
		}
		rawEntries, rollbackHeights := dumpRawLevelDB(cachePath)
		rawSHA3 := hashKVEntries(rawEntries)
		mgr, err = cachestorage.NewCacheDBManager(lifeDir)
		if err != nil {
			panic(err)
		}

		exportedRaw := rawEntries
		if !includeFullEntries {
			exportedRaw = []ChainKVEntry{}
		}

		return &CacheCheckpointVector{
			FrontierHeight:  frontier.Height,
			FrontierHashHex: toHex(frontier.Hash.Bytes()),
			RollbackHeights: rollbackHeights,
			RawDBCount:      len(rawEntries),
			RawDBSHA3Hex:    rawSHA3,
			RawDBEntries:    exportedRaw,
			StorageEntries:  storageEntries,
			HistoricalReads: reads,
		}
	}

	buildCachePatchAt := func(h uint64, blocks []*nom.AccountBlock, ledgerChanges db.Patch) []byte {
		curF := cachestorage.GetFrontierIdentifier(mgr.DB())
		cs := cache.NewCacheStore(curF, mgr)
		if cs == nil {
			panic("NewCacheStore nil")
		}
		common.DealWithErr(cs.ApplyMomentum(&nom.DetailedMomentum{
			Momentum:      &nom.Momentum{Height: h, Hash: heightHash(h)},
			AccountBlocks: blocks,
		}, ledgerChanges))
		p, err := cs.Changes()
		if err != nil {
			panic(err)
		}
		return p.Dump()
	}

	ops := []CacheManagerOp{}

	doAdd := func(name string, h uint64, patchDump []byte, checkpoint bool, fullEntries bool, queryHeights []uint64) {
		pClone, err := db.NewPatchFromDump(patchDump)
		if err != nil {
			panic(err)
		}
		addErr := mgr.Add(types.HashHeight{Hash: heightHash(h), Height: h}, pClone)
		var cp *CacheCheckpointVector
		if checkpoint && addErr == nil {
			cp = captureCheckpoint(fullEntries, queryHeights)
		}
		ops = append(ops, CacheManagerOp{
			Name:          name,
			OpKind:        "add",
			Height:        h,
			HashHex:       toHex(heightHash(h).Bytes()),
			PatchDumpHex:  toHex(patchDump),
			ExpectedError: errStr(addErr),
			Checkpoint:    cp,
		})
	}

	doPop := func(name string, checkpoint bool, fullEntries bool, queryHeights []uint64) {
		popErr := mgr.Pop()
		var cp *CacheCheckpointVector
		if checkpoint {
			cp = captureCheckpoint(fullEntries, queryHeights)
		}
		ops = append(ops, CacheManagerOp{
			Name:          name,
			OpKind:        "pop",
			ExpectedError: errStr(popErr),
			Checkpoint:    cp,
		})
	}

	// Height 1: fused(alice=1000, bob=500), chain_plasma(alice=21000),
	// DynamicPlasmaSpork activated with EnforcementHeight=1 (MUST still return false at height 1!).
	in1 := db.NewPatch()
	in1.Put(makeLedgerFusedKey(alice), makeFusedValue(big.NewInt(1000)))
	in1.Put(makeLedgerFusedKey(bob), makeFusedValue(big.NewInt(500)))
	in1.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(21000)))
	in1.Put(makeLedgerSporkKey(dpSpork.SporkId), makeSporkData(dpSpork.SporkId, "dynamic-plasma", "dp", true, 1))
	patch1 := buildCachePatchAt(1, []*nom.AccountBlock{dummyBlock(alice, 1, 0)}, in1)
	doAdd("add_h1_height1_spork_always_false", 1, patch1, true, true, []uint64{1, 2})

	// Height 2: update alice fused=2500, DELETE bob fused (-> present-empty [0x00]!),
	// update alice chain_plasma=42000, add unactivated HtlcSpork & BridgeSpork(EnforcementHeight=5).
	in2 := db.NewPatch()
	in2.Put(makeLedgerFusedKey(alice), makeFusedValue(big.NewInt(2500)))
	in2.Delete(makeLedgerFusedKey(bob))
	in2.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(42000)))
	in2.Put(makeLedgerSporkKey(htlcSpork.SporkId), makeSporkData(htlcSpork.SporkId, "htlc", "unactivated", false, 0))
	in2.Put(makeLedgerSporkKey(bridgeSpork.SporkId), makeSporkData(bridgeSpork.SporkId, "bridge", "enforces-at-5", true, 5))
	patch2 := buildCachePatchAt(2, []*nom.AccountBlock{dummyBlock(bob, 1, 0)}, in2)
	doAdd("add_h2_delete_bob_present_empty", 2, patch2, true, true, []uint64{1, 2, 3})

	// Height 3: alice sends block acknowledging height 2 -> pruneAccountCache emits Delete for alice's h=1 entries!
	// Under 0x55 full_delete=true, alice's h=1 entries are physically removed from 0x55 while bob's h=2 [0x00] stays!
	in3 := db.NewPatch()
	in3.Put(makeLedgerFusedKey(alice), makeFusedValue(big.NewInt(3500)))
	in3.Put(makeLedgerChainPlasmaKey(alice), common.BigIntToBytes(big.NewInt(63000)))
	patch3 := buildCachePatchAt(3, []*nom.AccountBlock{dummyBlock(alice, 2, 2)}, in3)
	doAdd("add_h3_prune_full_delete_0x55", 3, patch3, true, true, []uint64{1, 2, 3, 4})

	// Pop height 3: replays 0x77||be_u64(3) rollback patch -> restores alice's pruned h=1 entries & removes h=3!
	doPop("pop_h3_restores_pruned_h1", true, true, []uint64{1, 2, 3})

	// Re-add height 3, then height 4 (bridge still false), then height 5 (bridge flips true!).
	doAdd("readd_h3", 3, patch3, false, false, nil)
	in4 := db.NewPatch()
	in4.Put(makeLedgerChainPlasmaKey(bob), common.BigIntToBytes(big.NewInt(10004)))
	patch4 := buildCachePatchAt(4, []*nom.AccountBlock{dummyBlock(bob, 2, 0)}, in4)
	doAdd("add_h4_bridge_not_yet_active", 4, patch4, true, false, []uint64{4})

	in5 := db.NewPatch()
	in5.Put(makeLedgerChainPlasmaKey(bob), common.BigIntToBytes(big.NewInt(10005)))
	patch5 := buildCachePatchAt(5, []*nom.AccountBlock{dummyBlock(bob, 3, 0)}, in5)
	doAdd("add_h5_bridge_becomes_active", 5, patch5, true, true, []uint64{1, 2, 4, 5})

	// Advance heights 6..=105 to test exact 100-height rollback retention (heights 1..=5 evicted!).
	for h := uint64(6); h <= 105; h++ {
		p := db.NewPatch()
		// Deterministic small key per height (mirrors account chain plasma counter key)
		k := common.JoinBytes([]byte{0x02, 0x01}, bob.Bytes(), common.Uint64ToBytes(h))
		p.Put(k, common.BigIntToBytes(big.NewInt(int64(10000+h))))
		needCP := h == 100 || h == 101 || h == 105
		var qh []uint64
		if needCP {
			qh = []uint64{5, h}
		}
		doAdd(fmt.Sprintf("add_h%d", h), h, p.Dump(), needCP, false, qh)
	}

	// Pop 100 times (height 105 down to height 5): EVERY ONE MUST SUCCEED!
	for i := 1; i <= 100; i++ {
		needCP := i == 100
		var qh []uint64
		if needCP {
			qh = []uint64{1, 2, 5, 6}
		}
		doPop(fmt.Sprintf("pop_retention_%03d", i), needCP, i == 100, qh)
	}

	// 101st pop (at height 5, whose rollback key 0x77||be_u64(5) was evicted at height 105): MUST FAIL!
	doPop("pop_101st_evicted_fails", true, true, []uint64{5})

	// Stop idempotency + post-stop closed errors
	stop1Err := mgr.Stop()
	ops = append(ops, CacheManagerOp{Name: "stop_first", OpKind: "stop", ExpectedError: errStr(stop1Err)})
	stop2Err := mgr.Stop()
	ops = append(ops, CacheManagerOp{Name: "stop_second_idempotent", OpKind: "stop", ExpectedError: errStr(stop2Err)})
	if mgr.DB() != nil {
		panic("expected nil DB after Stop")
	}
	if cache.NewCacheStore(types.HashHeight{Hash: heightHash(5), Height: 5}, mgr) != nil {
		panic("expected nil CacheStore after Stop")
	}
	addStoppedErr := mgr.Add(types.HashHeight{Hash: heightHash(6), Height: 6}, db.NewPatch())
	ops = append(ops, CacheManagerOp{
		Name:          "add_after_stop",
		OpKind:        "add",
		Height:        6,
		HashHex:       toHex(heightHash(6).Bytes()),
		PatchDumpHex:  "",
		ExpectedError: errStr(addStoppedErr),
	})
	popStoppedErr := mgr.Pop()
	ops = append(ops, CacheManagerOp{Name: "pop_after_stop", OpKind: "pop", ExpectedError: errStr(popStoppedErr)})
	compactStoppedErr := mgr.Compact()
	ops = append(ops, CacheManagerOp{Name: "compact_after_stop", OpKind: "compact", ExpectedError: errStr(compactStoppedErr)})

	return CacheScenarioVector{
		Addresses: CacheAddresses{
			Alice:          alice.String(),
			Bob:            bob.String(),
			PlasmaContract: types.PlasmaContract.String(),
			SporkContract:  types.SporkContract.String(),
		},
		Sporks: CacheSporkIDs{
			DynamicPlasmaHex:      toHex(dpSpork.SporkId.Bytes()),
			HtlcHex:               toHex(htlcSpork.SporkId.Bytes()),
			BridgeAndLiquidityHex: toHex(bridgeSpork.SporkId.Bytes()),
		},
		ExtractorCases: extractorCases,
		ManagerLifecycle: CacheManagerLifecycleVector{
			RollbackCacheSize: cachestorage.GetRollbackCacheSize(),
			Ops:               ops,
		},
	}
}

// --- Section 3 generator: GetMomentumsByHeight & GetMomentumBeforeTime ---

type detGenesisStub struct {
	genesisMomentum *nom.Momentum
	sporkAddress    types.Address
}

func (g *detGenesisStub) ChainIdentifier() uint64                      { return g.genesisMomentum.ChainIdentifier }
func (g *detGenesisStub) IsGenesisMomentum(h types.Hash) bool          { return h == g.genesisMomentum.Hash }
func (g *detGenesisStub) GetGenesisMomentum() *nom.Momentum            { return g.genesisMomentum }
func (g *detGenesisStub) GetGenesisTransaction() *nom.MomentumTransaction { return nil }
func (g *detGenesisStub) GetSporkAddress() *types.Address              { return &g.sporkAddress }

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

	memDB := db.NewMemDB()
	chainMomentums := make([]ChainMomentumEntry, 0, len(timestamps))
	momentums := make([]*nom.Momentum, 0, len(timestamps))
	prevHash := types.ZeroHash
	for i, tsSec := range timestamps {
		h := uint64(i + 1)
		m := makeDetMomentum(h, prevHash, tsSec)
		data := mustSerializeMomentum(m)
		if err := db.SetFrontier(memDB, m.Identifier(), data); err != nil {
			panic(err)
		}
		momentums = append(momentums, m)
		chainMomentums = append(chainMomentums, ChainMomentumEntry{
			Height:       h,
			HashHex:      toHex(m.Hash.Bytes()),
			TimestampSec: tsSec,
			ProtoHex:     toHex(data),
		})
		prevHash = m.Hash
	}

	gen := &detGenesisStub{
		genesisMomentum: momentums[0],
		sporkAddress:    detChainAddr("chain-oracle-spork"),
	}
	ms := momentum.NewStore(gen, memDB)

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
		got, err := ms.GetMomentumsByHeight(sp.height, sp.higher, sp.count)
		heights := []uint64{}
		hashes := []string{}
		for _, m := range got {
			heights = append(heights, m.Height)
			hashes = append(hashes, toHex(m.Hash.Bytes()))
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
		got, err := ms.GetMomentumsByHash(sp.hash, sp.higher, sp.count)
		heights := []uint64{}
		for _, m := range got {
			heights = append(heights, m.Height)
		}
		byHashCases = append(byHashCases, GetMomentumsByHashCase{
			Name:            sp.name,
			HashHex:         toHex(sp.hash.Bytes()),
			Higher:          sp.higher,
			Count:           sp.count,
			ExpectedHeights: heights,
			ExpectedError:   errStr(err),
		})
	}

	// Hole below frontier error case
	holeDB := db.NewMemDB()
	holeFrontier := makeDetMomentum(3, detChainHash("hole-prev-2"), 1700000020)
	holeBytes := mustSerializeMomentum(holeFrontier)
	common.DealWithErr(db.SetFrontier(holeDB, holeFrontier.Identifier(), holeBytes))
	holeMS := momentum.NewStore(nil, holeDB)
	_, holeErr := holeMS.GetMomentumsByHeight(1, true, 3)
	if holeErr == nil {
		panic("expected hole below frontier error")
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
		q := time.Unix(sp.sec, sp.nsec).UTC()
		got, err := ms.GetMomentumBeforeTime(&q)
		var expH *uint64
		var expHash *string
		if got != nil {
			h := got.Height
			expH = &h
			hs := toHex(got.Hash.Bytes())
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
			FrontierMomentumProtoHex: toHex(holeBytes),
			QueryHeight:              1,
			Higher:                   true,
			Count:                    3,
			ExpectedError:            holeErr.Error(),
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
