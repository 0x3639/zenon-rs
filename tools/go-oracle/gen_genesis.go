package main

import (
	"bytes"
	"encoding/json"
	"sort"

	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/genesis"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
)

type GenesisVectors struct {
	Meta            VectorMeta              `json:"meta"`
	MainnetGenesis  MainnetGenesisVector    `json:"mainnet_embedded_genesis"`
	MockGenesis     MockGenesisVector       `json:"mock_genesis"`
	PlasmaVariables []PlasmaVariablesVector `json:"plasma_variables"`
}

// PlasmaVariablesVector is the mock genesis with another chain identifier and with VariablesJSON
// as PlasmaConfig.Variables. CheckGenesis refuses it with Error, or BuildGenesis makes the
// momentum and stores StoredHex in the plasma contract.
type PlasmaVariablesVector struct {
	Name                string `json:"name"`
	ChainIdentifier     uint64 `json:"chain_identifier"`
	VariablesJSON       string `json:"variables_json"`
	Error               string `json:"error,omitempty"`
	MomentumHash        string `json:"momentum_hash,omitempty"`
	MomentumChangesHash string `json:"momentum_changes_hash,omitempty"`
	PlasmaChangesHash   string `json:"plasma_changes_hash,omitempty"`
	StoredHex           string `json:"stored_hex,omitempty"`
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

func contentHash(content nom.MomentumContent) string {
	return types.NewHash(content.Bytes()).String()
}

// genesisBalances decodes the [0x03] || zts balance entries of a genesis account patch.
func genesisBalances(patch *storage.Patch) []TokenBalancePair {
	bals := []TokenBalancePair{}
	mustNoErr(patch.ForEach(func(k, v []byte, deleted bool) error {
		if deleted || len(k) != 1+types.ZTSSize || k[0] != 0x03 {
			return nil
		}
		bals = append(bals, TokenBalancePair{
			TokenStandard: must(types.BytesToZTS(k[1:])).String(),
			AmountDec:     must(common.FromBytes(v)).String(),
		})
		return nil
	}))
	sort.Slice(bals, func(i, j int) bool { return bals[i].TokenStandard < bals[j].TokenStandard })
	return bals
}

func generateGenesis() *GenesisVectors {
	out := &GenesisVectors{
		Meta: makeMeta("genesis"),
	}

	// 1. Mainnet embedded genesis (Alphanet, ChainIdentifier = 1)
	mainnetCfg := must(genesis.LoadEmbeddedAlphanetGenesis())
	mMain := must(genesis.BuildGenesis(mainnetCfg)).Detailed.Momentum
	mMainProto := must(mMain.SerializeProto())

	extractHeaders := func(start, end int) []AccountHeaderField {
		res := make([]AccountHeaderField, 0, end-start)
		for i := start; i < end && i < len(mMain.Content); i++ {
			h := mMain.Content[i]
			res = append(res, AccountHeaderField{Address: h.Address.String(), Hash: h.Hash.String(), Height: h.Height})
		}
		return res
	}
	firstN := min(5, len(mMain.Content))
	lastStart := max(0, len(mMain.Content)-5)

	sporkAddrStr := ""
	if mainnetCfg.SporkAddress != nil {
		sporkAddrStr = mainnetCfg.SporkAddress.String()
	}

	out.MainnetGenesis = MainnetGenesisVector{
		ChainIdentifier:     mainnetCfg.ChainIdentifier,
		SporkAddress:        sporkAddrStr,
		MomentumHash:        mMain.Hash.String(),
		MomentumHeight:      mMain.Height,
		MomentumVersion:     mMain.Version,
		MomentumTimestamp:   mMain.TimestampUnix,
		MomentumDataHex:     toHex(mMain.Data),
		MomentumChangesHash: mMain.ChangesHash.String(),
		ContentHash:         contentHash(mMain.Content),
		ContentCount:        len(mMain.Content),
		FirstContentHeaders: extractHeaders(0, firstN),
		LastContentHeaders:  extractHeaders(lastStart, len(mMain.Content)),
		MomentumProtoHex:    toHex(mMainProto),
		MomentumProtoSize:   len(mMainProto),
	}

	// 2. Mock genesis (ChainIdentifier = 100) + every height-1 genesis account block
	out.MockGenesis = makeMockGenesisVector(mockGenesisConfig())
	out.PlasmaVariables = makePlasmaVariablesVectors()
	return out
}

func makePlasmaVariablesVectors() []PlasmaVariablesVector {
	defaults := pow.DefaultPlasmaVariables()
	with := func(change func(*pow.PlasmaVariables)) pow.PlasmaVariables {
		v := defaults
		change(&v)
		return v
	}
	const mockChain = 100
	var out []PlasmaVariablesVector
	for _, c := range []struct {
		name    string
		chainID uint64
		vars    pow.PlasmaVariables
	}{
		{"defaults", mockChain, defaults},
		{"every_value_changed", mockChain, pow.PlasmaVariables{
			MaxBasePlasmaInMomentum: 4 * pow.MinMaxBasePlasmaInMomentum,
			FusedPlasmaTarget:       pow.MinMaxBasePlasmaInMomentum,
			PowPlasmaTarget:         2 * pow.MinMaxBasePlasmaInMomentum,
			MaxPriceChangePercent:   25,
			PriceChangeDenominator:  7,
		}},
		{"momentum_limit_too_low", mockChain, with(func(v *pow.PlasmaVariables) {
			v.MaxBasePlasmaInMomentum = pow.MinMaxBasePlasmaInMomentum - 1
			v.FusedPlasmaTarget, v.PowPlasmaTarget = 1, 1
		})},
		{"targets_above_the_momentum_limit", mockChain, with(func(v *pow.PlasmaVariables) {
			v.PowPlasmaTarget = v.MaxBasePlasmaInMomentum - v.FusedPlasmaTarget + 1
		})},
		{"target_zero", mockChain, with(func(v *pow.PlasmaVariables) { v.FusedPlasmaTarget = 0 })},
		{"price_change_zero", mockChain, with(func(v *pow.PlasmaVariables) { v.MaxPriceChangePercent = 0 })},
		{"denominator_zero", mockChain, with(func(v *pow.PlasmaVariables) { v.PriceChangeDenominator = 0 })},
		{"alphanet", 1, defaults},
		// The chain is checked before the values.
		{"alphanet_with_a_zero_target", 1, with(func(v *pow.PlasmaVariables) { v.FusedPlasmaTarget = 0 })},
	} {
		cfg := mockGenesisConfig()
		cfg.ChainIdentifier = c.chainID
		cfg.PlasmaConfig.Variables = genesis.PlasmaVariablesGenesisFromPow(c.vars)
		vector := PlasmaVariablesVector{
			Name:            c.name,
			ChainIdentifier: c.chainID,
			VariablesJSON:   mustJSONString(cfg.PlasmaConfig.Variables),
		}
		if err := genesis.CheckGenesis(cfg); err != nil {
			vector.Error = err.Error()
			out = append(out, vector)
			continue
		}
		built := must(genesis.BuildGenesis(cfg))
		vector.MomentumHash = built.Detailed.Momentum.Hash.String()
		vector.MomentumChangesHash = built.Detailed.Momentum.ChangesHash.String()
		for _, block := range built.Detailed.AccountBlocks {
			if block.Address == types.PlasmaContract {
				vector.PlasmaChangesHash = block.ChangesHash.String()
			}
		}
		// [0x04] is the storage of a contract, [0x03] the key of the variables in it.
		mustNoErr(built.AccountPatches[types.PlasmaContract].ForEach(func(k, v []byte, deleted bool) error {
			if !deleted && bytes.Equal(k, []byte{0x04, 0x03}) {
				vector.StoredHex = toHex(v)
			}
			return nil
		}))
		out = append(out, vector)
	}
	return out
}

func makeMockGenesisVector(cfg *genesis.GenesisConfig) MockGenesisVector {
	built := must(genesis.BuildGenesis(cfg))
	mMock := built.Detailed.Momentum
	acctBlocks := make([]GenesisAccountBlockVector, 0, len(built.Detailed.AccountBlocks))
	for _, blk := range built.Detailed.AccountBlocks {
		acctBlocks = append(acctBlocks, GenesisAccountBlockVector{
			Address:     blk.Address.String(),
			Hash:        blk.Hash.String(),
			Height:      blk.Height,
			ChangesHash: blk.ChangesHash.String(),
			Balances:    genesisBalances(built.AccountPatches[blk.Address]),
			ProtoHex:    toHex(must(blk.SerializeProto())),
			JSON:        mustJSONString(blk),
		})
	}
	sort.Slice(acctBlocks, func(i, j int) bool { return acctBlocks[i].Address < acctBlocks[j].Address })

	return MockGenesisVector{
		ChainIdentifier:     cfg.ChainIdentifier,
		SporkAddress:        cfg.SporkAddress.String(),
		ConfigJSON:          compactJSON(must(genesis.MarshalGenesisJSON(cfg))),
		MomentumHash:        mMock.Hash.String(),
		MomentumHeight:      mMock.Height,
		MomentumVersion:     mMock.Version,
		MomentumTimestamp:   mMock.TimestampUnix,
		MomentumDataHex:     toHex(mMock.Data),
		MomentumChangesHash: mMock.ChangesHash.String(),
		ContentHash:         contentHash(mMock.Content),
		ContentCount:        len(mMock.Content),
		MomentumProtoHex:    toHex(must(mMock.SerializeProto())),
		MomentumJSON:        mustJSONString(mMock),
		AccountBlocks:       acctBlocks,
	}
}

// compactJSON strips the indentation MarshalGenesisJSON writes.
func compactJSON(raw []byte) string {
	var buf bytes.Buffer
	mustNoErr(json.Compact(&buf, raw))
	return buf.String()
}
