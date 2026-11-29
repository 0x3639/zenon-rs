package main

import (
	"fmt"
	"sort"

	"github.com/zenon-network/go-zenon/chain"
	cache "github.com/zenon-network/go-zenon/chain/cache/storage"
	"github.com/zenon-network/go-zenon/chain/genesis"
	g "github.com/zenon-network/go-zenon/chain/genesis/mock"
	"github.com/zenon-network/go-zenon/common/db"
	"github.com/zenon-network/go-zenon/common/types"
)

type GenesisVectors struct {
	Meta           VectorMeta            `json:"meta"`
	MainnetGenesis MainnetGenesisVector  `json:"mainnet_embedded_genesis"`
	MockGenesis    MockGenesisVector     `json:"mock_genesis"`
}

type MainnetGenesisVector struct {
	ChainIdentifier     uint64               `json:"chain_identifier"`
	SporkAddress        string               `json:"spork_address"`
	MomentumHash        string               `json:"momentum_hash"`
	MomentumHeight      uint64               `json:"momentum_height"`
	MomentumVersion     uint64               `json:"momentum_version"`
	MomentumTimestamp   uint64               `json:"momentum_timestamp_unix"`
	MomentumDataHex     string               `json:"momentum_data_hex"`
	MomentumChangesHash string               `json:"momentum_changes_hash"`
	ContentHash         string               `json:"content_hash"`
	ContentCount        int                  `json:"content_count"`
	FirstContentHeaders []AccountHeaderField `json:"first_content_headers"`
	LastContentHeaders  []AccountHeaderField `json:"last_content_headers"`
	MomentumProtoHex    string               `json:"momentum_proto_hex"`
	MomentumProtoSize   int                  `json:"momentum_proto_size"`
}

type TokenBalancePair struct {
	TokenStandard string `json:"token_standard"`
	AmountDec     string `json:"amount_dec"`
}

type GenesisAccountBlockVector struct {
	Address     string             `json:"address"`
	Hash        string             `json:"hash"`
	Height      uint64             `json:"height"`
	ChangesHash string             `json:"changes_hash"`
	Balances    []TokenBalancePair `json:"balances"`
	ProtoHex    string             `json:"proto_hex"`
	JSON        string             `json:"json"`
}

type MockGenesisVector struct {
	ChainIdentifier     uint64                      `json:"chain_identifier"`
	SporkAddress        string                      `json:"spork_address"`
	ConfigJSON          string                      `json:"config_json"`
	MomentumHash        string                      `json:"momentum_hash"`
	MomentumHeight      uint64                      `json:"momentum_height"`
	MomentumVersion     uint64                      `json:"momentum_version"`
	MomentumTimestamp   uint64                      `json:"momentum_timestamp_unix"`
	MomentumDataHex     string                      `json:"momentum_data_hex"`
	MomentumChangesHash string                      `json:"momentum_changes_hash"`
	ContentHash         string                      `json:"content_hash"`
	ContentCount        int                         `json:"content_count"`
	MomentumProtoHex    string                      `json:"momentum_proto_hex"`
	MomentumJSON        string                      `json:"momentum_json"`
	AccountBlocks       []GenesisAccountBlockVector `json:"account_blocks"`
}

func generateGenesis() *GenesisVectors {
	out := &GenesisVectors{
		Meta: makeMeta("genesis"),
	}

	// 1. Mainnet embedded genesis (Alphanet, ChainIdentifier = 1)
	mainnetGen, err := genesis.MakeEmbeddedGenesisConfig()
	if err != nil {
		panic(fmt.Sprintf("MakeEmbeddedGenesisConfig: %v", err))
	}
	expectedMainnetHash := types.HexToHashPanic("9e204601d1b7b1427fe12bc82622e610d8a6ad43c40abf020eb66e538bb8eeb0")
	mMain := mainnetGen.GetGenesisMomentum()
	if mMain.Hash != expectedMainnetHash {
		panic(fmt.Sprintf("mainnet genesis hash mismatch: got %s want %s", mMain.Hash, expectedMainnetHash))
	}
	mMainProto, err := mMain.Serialize()
	if err != nil {
		panic(err)
	}

	extractHeaders := func(start, end int) []AccountHeaderField {
		res := make([]AccountHeaderField, 0, end-start)
		for i := start; i < end && i < len(mMain.Content); i++ {
			h := mMain.Content[i]
			res = append(res, AccountHeaderField{Address: h.Address.String(), Hash: h.Hash.String(), Height: h.Height})
		}
		return res
	}
	firstN := 5
	if len(mMain.Content) < firstN {
		firstN = len(mMain.Content)
	}
	lastStart := len(mMain.Content) - 5
	if lastStart < 0 {
		lastStart = 0
	}

	sporkAddrStr := ""
	if mainnetGen.GetSporkAddress() != nil {
		sporkAddrStr = mainnetGen.GetSporkAddress().String()
	}

	out.MainnetGenesis = MainnetGenesisVector{
		ChainIdentifier:     mainnetGen.ChainIdentifier(),
		SporkAddress:        sporkAddrStr,
		MomentumHash:        mMain.Hash.String(),
		MomentumHeight:      mMain.Height,
		MomentumVersion:     mMain.Version,
		MomentumTimestamp:   mMain.TimestampUnix,
		MomentumDataHex:     toHex(mMain.Data),
		MomentumChangesHash: mMain.ChangesHash.String(),
		ContentHash:         mMain.Content.Hash().String(),
		ContentCount:        len(mMain.Content),
		FirstContentHeaders: extractHeaders(0, firstN),
		LastContentHeaders:  extractHeaders(lastStart, len(mMain.Content)),
		MomentumProtoHex:    toHex(mMainProto),
		MomentumProtoSize:   len(mMainProto),
	}

	// 2. Mock genesis (ChainIdentifier = 100) + all height-1 genesis account blocks via real chain.Init
	mockGen := genesis.NewGenesis(g.EmbeddedGenesis)
	expectedMockHash := types.HexToHashPanic("0385d849ee33b94c8783288c148e3ae741c2ecec98b08b3f59d6bcc219168fe5")
	mMock := mockGen.GetGenesisMomentum()
	if mMock.Hash != expectedMockHash {
		panic(fmt.Sprintf("mock genesis hash mismatch: got %s want %s", mMock.Hash, expectedMockHash))
	}
	mMockProto, err := mMock.Serialize()
	if err != nil {
		panic(err)
	}

	// Initialize an actual in-memory/temp chain with mockGen so we can extract every exact height-1 AccountBlock & balance!
	ot := newOracleT("genesis-mock")
	defer ot.Cleanup()
	chainMgr, err := db.NewLevelDBManager(ot.TempDir())
	if err != nil {
		panic(err)
	}
	cacheMgr, err := cache.NewCacheDBManager(ot.TempDir())
	if err != nil {
		panic(err)
	}
	ch := chain.NewChain(chainMgr, cacheMgr, mockGen)
	if err := ch.Init(); err != nil {
		panic(err)
	}
	defer ch.Stop()

	momStore := ch.GetFrontierMomentumStore()
	acctBlocks := make([]GenesisAccountBlockVector, 0, len(mMock.Content))
	for _, hdr := range mMock.Content {
		blk, err := momStore.GetAccountBlockByHash(hdr.Hash)
		if err != nil || blk == nil {
			panic(fmt.Sprintf("missing genesis account block %s: %v", hdr.Hash, err))
		}
		blkProto, err := blk.Serialize()
		if err != nil {
			panic(err)
		}
		acctStore := ch.GetFrontierAccountStore(hdr.Address)
		balMap, err := acctStore.GetBalanceMap()
		if err != nil {
			panic(err)
		}
		bals := make([]TokenBalancePair, 0, len(balMap))
		for zts, amt := range balMap {
			bals = append(bals, TokenBalancePair{
				TokenStandard: zts.String(),
				AmountDec:     amt.String(),
			})
		}
		sort.Slice(bals, func(i, j int) bool { return bals[i].TokenStandard < bals[j].TokenStandard })

		acctBlocks = append(acctBlocks, GenesisAccountBlockVector{
			Address:     hdr.Address.String(),
			Hash:        blk.Hash.String(),
			Height:      blk.Height,
			ChangesHash: blk.ChangesHash.String(),
			Balances:    bals,
			ProtoHex:    toHex(blkProto),
			JSON:        mustJSONString(blk),
		})
	}
	sort.Slice(acctBlocks, func(i, j int) bool { return acctBlocks[i].Address < acctBlocks[j].Address })

	out.MockGenesis = MockGenesisVector{
		ChainIdentifier:     mockGen.ChainIdentifier(),
		SporkAddress:        mockGen.GetSporkAddress().String(),
		ConfigJSON:          mustJSONString(g.EmbeddedGenesis),
		MomentumHash:        mMock.Hash.String(),
		MomentumHeight:      mMock.Height,
		MomentumVersion:     mMock.Version,
		MomentumTimestamp:   mMock.TimestampUnix,
		MomentumDataHex:     toHex(mMock.Data),
		MomentumChangesHash: mMock.ChangesHash.String(),
		ContentHash:         mMock.Content.Hash().String(),
		ContentCount:        len(mMock.Content),
		MomentumProtoHex:    toHex(mMockProto),
		MomentumJSON:        mustJSONString(mMock),
		AccountBlocks:       acctBlocks,
	}

	return out
}
