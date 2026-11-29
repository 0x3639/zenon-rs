package main

import (
	"bytes"
	"crypto/ed25519"
	"encoding/binary"
	"fmt"
	"math"
	"math/big"
	"reflect"
	"sort"
	"strings"

	"github.com/zenon-network/go-zenon/chain"
	"github.com/zenon-network/go-zenon/chain/account"
	g "github.com/zenon-network/go-zenon/chain/genesis/mock"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/chain/store"
	"github.com/zenon-network/go-zenon/common/db"
	"github.com/zenon-network/go-zenon/common/types"
	api "github.com/zenon-network/go-zenon/consensus/api"
	"github.com/zenon-network/go-zenon/common"
	"github.com/zenon-network/go-zenon/vm"
	"github.com/zenon-network/go-zenon/vm/abi"
	"github.com/zenon-network/go-zenon/vm/constants"
	"github.com/zenon-network/go-zenon/vm/embedded"
	"github.com/zenon-network/go-zenon/vm/embedded/definition"
	"github.com/zenon-network/go-zenon/vm/embedded/implementation"
	"github.com/zenon-network/go-zenon/vm/vm_context"
)

type ABIVectors struct {
	Meta                 VectorMeta             `json:"meta"`
	Contracts            []ABIContractVector    `json:"contracts"`
	TypeEdgeCases        []ABITypeEdgeVector    `json:"type_edge_cases"`
	PaddingCanonical     []ABIPaddingEdgeVector `json:"padding_and_canonical_edge_cases"`
	AliasedArrayCases    []ABIAliasedCase       `json:"aliased_dynamic_array_cases"`
	InvalidDecodeCases   []ABIInvalidDecodeCase `json:"invalid_decode_cases"`
	NonUTF8MethodCases   []ABINonUTF8MethodCase `json:"non_utf8_method_cases"`
	NonUTF8StorageCases  []ABINonUTF8StorageCase `json:"non_utf8_storage_cases"`
}

type ABIArgSpec struct {
	Name string `json:"name"`
	Type string `json:"type"`
}

type ABIArgValue struct {
	Name  string      `json:"name"`
	Type  string      `json:"type"`
	Value interface{} `json:"value"`
}

type ABIMethodVector struct {
	Name        string        `json:"name"`
	Signature   string        `json:"signature"`
	SelectorHex string        `json:"selector_hex"`
	Inputs      []ABIArgSpec  `json:"inputs"`
	Args        []ABIArgValue `json:"args"`
	EncodedHex  string        `json:"encoded_hex"`
	ArgsOnlyHex string        `json:"args_only_hex"`
}

type ABIVariableVector struct {
	Name       string        `json:"name"`
	Inputs     []ABIArgSpec  `json:"inputs"`
	Args       []ABIArgValue `json:"args"`
	EncodedHex string        `json:"encoded_hex"`
}

type ABIContractVector struct {
	Name      string              `json:"name"`
	Address   string              `json:"address"`
	Methods   []ABIMethodVector   `json:"methods"`
	Variables []ABIVariableVector `json:"variables"`
}

type ABITypeEdgeVector struct {
	Name           string        `json:"name"`
	ABISchemaJSON  string        `json:"abi_schema_json"`
	MethodName     string        `json:"method_name"`
	Signature      string        `json:"signature"`
	SelectorHex    string        `json:"selector_hex"`
	InputArgs      []ABIArgValue `json:"input_args"`
	EncodedHex     string        `json:"encoded_hex"`
	UnpackedValues []interface{} `json:"unpacked_values"`
	RepackedHex    string        `json:"repacked_hex"`
	RoundtripExact bool          `json:"roundtrip_exact"`
}

type ABIPaddingEdgeVector struct {
	Name                    string  `json:"name"`
	Description             string  `json:"description"`
	ContractName            string  `json:"contract_name"`
	ContractAddress         string  `json:"contract_address"`
	MethodName              string  `json:"method_name"`
	InputHex                string  `json:"input_hex"`
	CanonicalHex            string  `json:"canonical_hex"`
	RawUnpackOK             bool    `json:"raw_unpack_ok"`
	RawUnpackError          *string `json:"raw_unpack_error,omitempty"`
	RepackedHex             string  `json:"repacked_hex,omitempty"`
	CheckNoTrailingPreDP    *string `json:"check_no_trailing_pre_dp_err,omitempty"`
	CheckNoTrailingPostDP   *string `json:"check_no_trailing_post_dp_err,omitempty"`
	SupervisorApplyPreDPErr *string `json:"supervisor_apply_pre_dp_err,omitempty"`
	SupervisorApplyPostDPErr *string `json:"supervisor_apply_post_dp_err,omitempty"`
}

type ABIAliasedCase struct {
	Name       string  `json:"name"`
	MethodName string  `json:"method_name"`
	NumElems   int     `json:"num_elems"`
	PayloadLen int     `json:"payload_len"`
	InputHex   string  `json:"input_hex"`
	Valid      bool    `json:"valid"`
	Error      *string `json:"error,omitempty"`
}

type ABIInvalidDecodeCase struct {
	Name          string `json:"name"`
	ContractName  string `json:"contract_name"`
	MethodName    string `json:"method_name"`
	IsEmptyMethod bool   `json:"is_empty_method"`
	InputHex      string `json:"input_hex"`
	Error         string `json:"error"`
}

type ABINonUTF8MethodCase struct {
	Name                   string  `json:"name"`
	ContractName           string  `json:"contract_name"`
	MethodName             string  `json:"method_name"`
	IdHex                  string  `json:"id_hex,omitempty"`
	RawNameHex             string  `json:"raw_name_hex"`
	RawDescriptionHex      string  `json:"raw_description_hex,omitempty"`
	Url                    string  `json:"url,omitempty"`
	ZnnFundsNeededDec      string  `json:"znn_funds_needed_dec,omitempty"`
	QsrFundsNeededDec      string  `json:"qsr_funds_needed_dec,omitempty"`
	Vote                   *uint8  `json:"vote,omitempty"`
	EncodedHex             string  `json:"encoded_hex"`
	UnpackedRawNameHex     string  `json:"unpacked_raw_name_hex"`
	UnpackedRawDescHex     string  `json:"unpacked_raw_description_hex,omitempty"`
	ValidateSendBlockError *string `json:"validate_send_block_error,omitempty"`
	RepackedHex            string  `json:"repacked_hex"`
}

type ABINonUTF8StorageCase struct {
	Name                string   `json:"name"`
	Kind                string   `json:"kind"`
	IdHex               string   `json:"id_hex"`
	Owner               string   `json:"owner,omitempty"`
	RawNameHex          string   `json:"raw_name_hex"`
	RawDescriptionHex   string   `json:"raw_description_hex,omitempty"`
	Url                 string   `json:"url,omitempty"`
	ZnnFundsNeededDec   string   `json:"znn_funds_needed_dec,omitempty"`
	QsrFundsNeededDec   string   `json:"qsr_funds_needed_dec,omitempty"`
	CreationTimestamp   int64    `json:"creation_timestamp,omitempty"`
	LastUpdateTimestamp int64    `json:"last_update_timestamp,omitempty"`
	Status              *uint8   `json:"status,omitempty"`
	PhaseIdsHex         []string `json:"phase_ids_hex"`
	Vote                *uint8   `json:"vote,omitempty"`
	StorageKeyHex       string   `json:"storage_key_hex"`
	StorageValueHex     string   `json:"storage_value_hex"`
	RoundtripRawNameHex string   `json:"roundtrip_raw_name_hex"`
	RoundtripRawDescHex string   `json:"roundtrip_raw_description_hex,omitempty"`
	LossyJSON           string   `json:"lossy_json"`
}

// serializeABIValue converts Go ABI runtime values into deterministic JSON-friendly values.
// Numbers >= uint64 or *big.Int are rendered as decimal strings (uint8/uint32/int32/int64 also clear),
// bytes as lowercase hex, addresses/zts as bech32, hashes as lowercase hex.
func serializeABIValue(t abi.Type, v interface{}) interface{} {
	switch t.T {
	case abi.AddressTy:
		return v.(types.Address).String()
	case abi.TokenStandardTy:
		return v.(types.ZenonTokenStandard).String()
	case abi.HashTy:
		return v.(types.Hash).String()
	case abi.BoolTy:
		return v.(bool)
	case abi.StringTy:
		return v.(string)
	case abi.BytesTy:
		return toHex(v.([]byte))
	case abi.FixedBytesTy:
		rv := reflect.ValueOf(v)
		buf := make([]byte, rv.Len())
		for i := 0; i < rv.Len(); i++ {
			buf[i] = byte(rv.Index(i).Uint())
		}
		return toHex(buf)
	case abi.UintTy:
		switch val := v.(type) {
		case uint8:
			return fmt.Sprintf("%d", val)
		case uint16:
			return fmt.Sprintf("%d", val)
		case uint32:
			return fmt.Sprintf("%d", val)
		case uint64:
			return fmt.Sprintf("%d", val)
		case *big.Int:
			return val.String()
		default:
			panic(fmt.Sprintf("unexpected uint go type %T", v))
		}
	case abi.IntTy:
		switch val := v.(type) {
		case int8:
			return fmt.Sprintf("%d", val)
		case int16:
			return fmt.Sprintf("%d", val)
		case int32:
			return fmt.Sprintf("%d", val)
		case int64:
			return fmt.Sprintf("%d", val)
		case *big.Int:
			return val.String()
		default:
			panic(fmt.Sprintf("unexpected int go type %T", v))
		}
	case abi.SliceTy, abi.ArrayTy:
		rv := reflect.ValueOf(v)
		out := make([]interface{}, rv.Len())
		for i := 0; i < rv.Len(); i++ {
			out[i] = serializeABIValue(*t.Elem, rv.Index(i).Interface())
		}
		return out
	default:
		panic(fmt.Sprintf("unsupported abi.Type %v", t))
	}
}

// synthesizeABIArg produces a deterministic, realistic Go value matching t.
func synthesizeABIArg(t abi.Type, seed int, argName string) interface{} {
	sampleAddrs := []types.Address{
		g.User1.Address,
		g.User2.Address,
		g.User3.Address,
		g.Pillar1.Address,
		g.Pillar2.Address,
		g.Spork.Address,
	}
	sampleZTS := []types.ZenonTokenStandard{
		types.ZnnTokenStandard,
		types.QsrTokenStandard,
		types.NewZenonTokenStandard([]byte("sample-token-1")),
	}
	switch t.T {
	case abi.AddressTy:
		return sampleAddrs[seed%len(sampleAddrs)]
	case abi.TokenStandardTy:
		return sampleZTS[seed%len(sampleZTS)]
	case abi.HashTy:
		return types.NewHash([]byte(fmt.Sprintf("abi-hash-%d-%s", seed, argName)))
	case abi.BoolTy:
		return seed%2 == 1
	case abi.StringTy:
		return fmt.Sprintf("zenon-%s-%d", argName, seed)
	case abi.BytesTy:
		b := make([]byte, 33)
		for i := range b {
			b[i] = byte((seed*17 + i) & 0xff)
		}
		return b
	case abi.FixedBytesTy:
		arr := reflect.New(t.Type).Elem()
		for i := 0; i < t.Size; i++ {
			arr.Index(i).SetUint(uint64((seed*13 + i + 1) & 0xff))
		}
		return arr.Interface()
	case abi.UintTy:
		switch t.Size {
		case 8:
			return uint8((seed*7 + 3) & 0xff)
		case 16:
			return uint16(1000 + seed*37)
		case 32:
			return uint32(100000 + seed*1009)
		case 64:
			return uint64(1000000000 + seed*123456)
		default:
			// uint256
			base := new(big.Int).Mul(big.NewInt(int64(seed+1)), big.NewInt(1_000_000_000_000))
			return base
		}
	case abi.IntTy:
		switch t.Size {
		case 8:
			return int8(-10 + (seed % 20))
		case 16:
			return int16(-500 + seed*13)
		case 32:
			return int32(10000 + seed*101)
		case 64:
			return int64(1000000000 + seed*3600)
		default:
			return big.NewInt(int64(seed+1) * 1000000)
		}
	case abi.SliceTy:
		n := 2
		slice := reflect.MakeSlice(t.Type, n, n)
		for i := 0; i < n; i++ {
			v := synthesizeABIArg(*t.Elem, seed*10+i+1, argName)
			slice.Index(i).Set(reflect.ValueOf(v))
		}
		return slice.Interface()
	case abi.ArrayTy:
		arr := reflect.New(t.Type).Elem()
		for i := 0; i < t.Size; i++ {
			v := synthesizeABIArg(*t.Elem, seed*10+i+1, argName)
			arr.Index(i).Set(reflect.ValueOf(v))
		}
		return arr.Interface()
	default:
		panic(fmt.Sprintf("cannot synthesize abi.Type %v", t))
	}
}

// Minimal stub context & chain for calling embedded.CheckNoTrailingBytes and vm.Supervisor.ApplyBlock
// identically to vm/supervisor_test.go (PR #339 / PL-8).
type oracleTrailCtx struct {
	store.Account
	dpEnforced bool
}

func (c *oracleTrailCtx) CacheStore() store.Cache                       { return nil }
func (c *oracleTrailCtx) MomentumStore() store.Momentum                 { return nil }
func (c *oracleTrailCtx) GetFrontierMomentum() (*nom.Momentum, error)   { return nil, nil }
func (c *oracleTrailCtx) GetGenesisMomentum() *nom.Momentum             { return nil }
func (c *oracleTrailCtx) Save()                                         {}
func (c *oracleTrailCtx) Reset()                                        {}
func (c *oracleTrailCtx) Done()                                         {}
func (c *oracleTrailCtx) AddBalance(*types.ZenonTokenStandard, *big.Int) {}
func (c *oracleTrailCtx) SubBalance(*types.ZenonTokenStandard, *big.Int) {}
func (c *oracleTrailCtx) IsAcceleratorSporkEnforced() bool              { return true }
func (c *oracleTrailCtx) IsHtlcSporkEnforced() bool                     { return true }
func (c *oracleTrailCtx) IsBridgeAndLiquiditySporkEnforced() bool       { return true }
func (c *oracleTrailCtx) IsDynamicPlasmaSporkEnforced() bool            { return c.dpEnforced }
func (c *oracleTrailCtx) IsPtlcSporkEnforced() bool                     { return true }
func (c *oracleTrailCtx) GetPillarWeights() (map[string]*big.Int, error) { return nil, nil }
func (c *oracleTrailCtx) EpochTicker() common.Ticker                    { return nil }
func (c *oracleTrailCtx) EpochStats(uint64) (*api.EpochStats, error)    { return nil, nil }
func (c *oracleTrailCtx) GetPillarDelegationsByEpoch(uint64) (map[string]*types.PillarDelegationDetail, error) {
	return nil, nil
}

var _ vm_context.AccountVmContext = (*oracleTrailCtx)(nil)

type oracleSupChain struct {
	chain.Chain
	momentumStore store.Momentum
	accountStore  store.Account
	cacheStore    store.Cache
}

func (c *oracleSupChain) ChainIdentifier() uint64                                { return 1 }
func (c *oracleSupChain) GetFrontierMomentumStore() store.Momentum               { return c.momentumStore }
func (c *oracleSupChain) GetAccountStore(_ types.Address, _ types.HashHeight) store.Account { return c.accountStore }
func (c *oracleSupChain) GetCacheStore(_ types.HashHeight) store.Cache           { return c.cacheStore }

type oracleSupMomentumStore struct {
	store.Momentum
	frontier *nom.Momentum
}

func (s *oracleSupMomentumStore) ChainIdentifier() uint64                     { return 1 }
func (s *oracleSupMomentumStore) Identifier() types.HashHeight                { return s.frontier.Identifier() }
func (s *oracleSupMomentumStore) GetFrontierMomentum() (*nom.Momentum, error) { return s.frontier, nil }
func (s *oracleSupMomentumStore) GetMomentumByHeight(height uint64) (*nom.Momentum, error) {
	if height == s.frontier.Height {
		return s.frontier, nil
	}
	return nil, nil
}

type oracleSupCache struct {
	store.Cache
	dynamicPlasma bool
	fusedQsr      *big.Int
}

func (c *oracleSupCache) IsSporkActive(spork *types.ImplementedSpork) (bool, error) {
	if spork == types.DynamicPlasmaSpork {
		return c.dynamicPlasma, nil
	}
	// Enable other contract sporks so all contracts resolve cleanly
	return spork == types.AcceleratorSpork || spork == types.BridgeAndLiquiditySpork ||
		spork == types.HtlcSpork || spork == types.PtlcSpork, nil
}
func (c *oracleSupCache) GetChainPlasma(types.Address) (*big.Int, error) { return big.NewInt(0), nil }
func (c *oracleSupCache) GetStakeBeneficialAmount(types.Address) (*big.Int, error) {
	return new(big.Int).Set(c.fusedQsr), nil
}

func abiWord(n int) []byte {
	b := make([]byte, abi.WordSize)
	binary.BigEndian.PutUint64(b[abi.WordSize-8:], uint64(n))
	return b
}

func abiPadToWord(b []byte) []byte {
	padded := make([]byte, (len(b)+abi.WordSize-1)/abi.WordSize*abi.WordSize)
	copy(padded, b)
	return padded
}

func buildAliasedArray(n int, payload []byte) []byte {
	var enc []byte
	enc = append(enc, abiWord(abi.WordSize)...)
	enc = append(enc, abiWord(n)...)
	for i := 0; i < n; i++ {
		enc = append(enc, abiWord(n*abi.WordSize)...)
	}
	enc = append(enc, abiWord(len(payload))...)
	enc = append(enc, abiPadToWord(payload)...)
	return enc
}

func generateABI() *ABIVectors {
	out := &ABIVectors{
		Meta: makeMeta("abi"),
	}

	contractSpecs := []struct {
		name string
		addr types.Address
		abi  abi.ABIContract
	}{
		{"Accelerator", types.AcceleratorContract, definition.ABIAccelerator},
		{"Bridge", types.BridgeContract, definition.ABIBridge},
		{"Htlc", types.HtlcContract, definition.ABIHtlc},
		{"Liquidity", types.LiquidityContract, definition.ABILiquidity},
		{"Pillar", types.PillarContract, definition.ABIPillars},
		{"Plasma", types.PlasmaContract, definition.ABIPlasma},
		{"Ptlc", types.PtlcContract, definition.ABIPtlc},
		{"Sentinel", types.SentinelContract, definition.ABISentinel},
		{"Spork", types.SporkContract, definition.ABISpork},
		{"Stake", types.StakeContract, definition.ABIStake},
		{"Swap", types.SwapContract, definition.ABISwap},
		{"Token", types.TokenContract, definition.ABIToken},
	}

	for cIdx, spec := range contractSpecs {
		cv := ABIContractVector{
			Name:    spec.name,
			Address: spec.addr.String(),
		}

		// Methods sorted by name
		methodNames := make([]string, 0, len(spec.abi.Methods))
		for name := range spec.abi.Methods {
			methodNames = append(methodNames, name)
		}
		sort.Strings(methodNames)

		for mIdx, mName := range methodNames {
			m := spec.abi.Methods[mName]
			inputs := make([]ABIArgSpec, len(m.Inputs))
			argsGo := make([]interface{}, len(m.Inputs))
			argsJSON := make([]ABIArgValue, len(m.Inputs))

			for aIdx, inp := range m.Inputs {
				inputs[aIdx] = ABIArgSpec{Name: inp.Name, Type: inp.Type.String()}
				v := synthesizeABIArg(inp.Type, cIdx*100+mIdx*10+aIdx+1, inp.Name)
				argsGo[aIdx] = v
				argsJSON[aIdx] = ABIArgValue{
					Name:  inp.Name,
					Type:  inp.Type.String(),
					Value: serializeABIValue(inp.Type, v),
				}
			}

			encoded, err := spec.abi.PackMethod(mName, argsGo...)
			if err != nil {
				panic(fmt.Sprintf("PackMethod %s.%s: %v", spec.name, mName, err))
			}

			// Verify roundtrip
			if len(m.Inputs) == 0 {
				if err := spec.abi.UnpackEmptyMethod(mName, encoded); err != nil {
					panic(fmt.Sprintf("UnpackEmptyMethod %s.%s: %v", spec.name, mName, err))
				}
			} else {
				unpacked, err := m.Inputs.UnpackValues(encoded[4:])
				if err != nil {
					panic(fmt.Sprintf("UnpackValues %s.%s: %v", spec.name, mName, err))
				}
				repacked, err := m.Inputs.Pack(unpacked...)
				if err != nil || !bytes.Equal(repacked, encoded[4:]) {
					panic(fmt.Sprintf("ABI roundtrip mismatch on %s.%s: %v", spec.name, mName, err))
				}
			}

			cv.Methods = append(cv.Methods, ABIMethodVector{
				Name:        mName,
				Signature:   m.Sig(),
				SelectorHex: toHex(m.Id()),
				Inputs:      inputs,
				Args:        argsJSON,
				EncodedHex:  toHex(encoded),
				ArgsOnlyHex: toHex(encoded[4:]),
			})
		}

		// Variables sorted by name
		varNames := make([]string, 0, len(spec.abi.Variables))
		for name := range spec.abi.Variables {
			varNames = append(varNames, name)
		}
		sort.Strings(varNames)

		for vIdx, vName := range varNames {
			vSpec := spec.abi.Variables[vName]
			inputs := make([]ABIArgSpec, len(vSpec.Inputs))
			argsGo := make([]interface{}, len(vSpec.Inputs))
			argsJSON := make([]ABIArgValue, len(vSpec.Inputs))
			for aIdx, inp := range vSpec.Inputs {
				inputs[aIdx] = ABIArgSpec{Name: inp.Name, Type: inp.Type.String()}
				v := synthesizeABIArg(inp.Type, 1000+cIdx*100+vIdx*10+aIdx+1, inp.Name)
				argsGo[aIdx] = v
				argsJSON[aIdx] = ABIArgValue{
					Name:  inp.Name,
					Type:  inp.Type.String(),
					Value: serializeABIValue(inp.Type, v),
				}
			}
			encoded, err := spec.abi.PackVariable(vName, argsGo...)
			if err != nil {
				panic(fmt.Sprintf("PackVariable %s.%s: %v", spec.name, vName, err))
			}
			unpacked, err := vSpec.Inputs.UnpackValues(encoded)
			if err != nil {
				panic(fmt.Sprintf("UnpackValues var %s.%s: %v", spec.name, vName, err))
			}
			repacked, err := vSpec.Inputs.Pack(unpacked...)
			if err != nil || !bytes.Equal(repacked, encoded) {
				panic(fmt.Sprintf("ABI var roundtrip mismatch on %s.%s: %v", spec.name, vName, err))
			}
			cv.Variables = append(cv.Variables, ABIVariableVector{
				Name:       vName,
				Inputs:     inputs,
				Args:       argsJSON,
				EncodedHex: toHex(encoded),
			})
		}

		out.Contracts = append(out.Contracts, cv)
	}

	// 2. Elementary & Compound Type Edge Cases
	edgeSchema := `[
		{"type":"function","name":"IntsAndUints","inputs":[
			{"name":"u8","type":"uint8"},
			{"name":"u32","type":"uint32"},
			{"name":"u64","type":"uint64"},
			{"name":"u256","type":"uint256"},
			{"name":"i64","type":"int64"},
			{"name":"i256","type":"int256"}
		]},
		{"type":"function","name":"ZenonTypes","inputs":[
			{"name":"addr","type":"address"},
			{"name":"zts","type":"tokenStandard"},
			{"name":"h","type":"hash"},
			{"name":"flag","type":"bool"}
		]},
		{"type":"function","name":"FixedBytes","inputs":[
			{"name":"b4","type":"bytes4"},
			{"name":"b32","type":"bytes32"}
		]},
		{"type":"function","name":"DynamicStringsAndBytes","inputs":[
			{"name":"s1","type":"string"},
			{"name":"b1","type":"bytes"},
			{"name":"s2","type":"string"}
		]},
		{"type":"function","name":"FixedStaticArray","inputs":[
			{"name":"nums","type":"uint64[3]"},
			{"name":"tail","type":"uint8"}
		]},
		{"type":"function","name":"FixedDynamicArray","inputs":[
			{"name":"strs","type":"string[2]"}
		]},
		{"type":"function","name":"EmptySlices","inputs":[
			{"name":"addrs","type":"address[]"},
			{"name":"strs","type":"string[]"},
			{"name":"blobs","type":"bytes[]"}
		]}
	]`
	edgeABI := abi.JSONToABIContract(strings.NewReader(edgeSchema))
	maxU256 := new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 256), big.NewInt(1))

	typeEdgeCases := []struct {
		name   string
		method string
		args   []interface{}
	}{
		{
			"ints_zeros_and_negative_one",
			"IntsAndUints",
			[]interface{}{uint8(0), uint32(0), uint64(0), big.NewInt(0), int64(-1), big.NewInt(-1)},
		},
		{
			"ints_extremes",
			"IntsAndUints",
			[]interface{}{uint8(255), uint32(math.MaxUint32), uint64(math.MaxUint64), maxU256, int64(math.MinInt64), new(big.Int).Set(common.BigP255m1)},
		},
		{
			"zenon_types_nonzero_true",
			"ZenonTypes",
			[]interface{}{g.User1.Address, types.ZnnTokenStandard, types.NewHash([]byte("zenon")), true},
		},
		{
			"zenon_types_zero_false",
			"ZenonTypes",
			[]interface{}{types.ZeroAddress, types.ZeroTokenStandard, types.ZeroHash, false},
		},
		{
			"fixed_bytes_right_padded",
			"FixedBytes",
			[]interface{}{[4]byte{0xde, 0xad, 0xbe, 0xef}, [32]byte{1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32}},
		},
		{
			"dynamic_boundary_lengths_0_32_33_utf8",
			"DynamicStringsAndBytes",
			[]interface{}{"", bytes.Repeat([]byte{0xab}, 32), "zenon-🚀-33bytes-boundary-check!!"},
		},
		{
			"fixed_static_array_inline",
			"FixedStaticArray",
			[]interface{}{[3]uint64{10, 20, 30}, uint8(99)},
		},
		{
			"fixed_dynamic_array_zenon_inline",
			"FixedDynamicArray",
			[]interface{}{[2]string{"hello", "world-beyond-short"}},
		},
		{
			"empty_dynamic_slices",
			"EmptySlices",
			[]interface{}{[]types.Address{}, []string{}, [][]byte{}},
		},
	}

	for _, tc := range typeEdgeCases {
		m := edgeABI.Methods[tc.method]
		encoded, err := edgeABI.PackMethod(tc.method, tc.args...)
		if err != nil {
			panic(fmt.Sprintf("edge PackMethod %s: %v", tc.name, err))
		}
		unpacked, err := m.Inputs.UnpackValues(encoded[4:])
		if err != nil {
			panic(fmt.Sprintf("edge UnpackValues %s: %v", tc.name, err))
		}
		repackedArgs, err := m.Inputs.Pack(unpacked...)
		if err != nil {
			panic(fmt.Sprintf("edge repack %s: %v", tc.name, err))
		}
		repackedFull := append(append([]byte(nil), m.Id()...), repackedArgs...)

		inArgs := make([]ABIArgValue, len(m.Inputs))
		unpackedJSON := make([]interface{}, len(m.Inputs))
		for i, inp := range m.Inputs {
			inArgs[i] = ABIArgValue{
				Name:  inp.Name,
				Type:  inp.Type.String(),
				Value: serializeABIValue(inp.Type, tc.args[i]),
			}
			unpackedJSON[i] = serializeABIValue(inp.Type, unpacked[i])
		}

		out.TypeEdgeCases = append(out.TypeEdgeCases, ABITypeEdgeVector{
			Name:           tc.name,
			ABISchemaJSON:  edgeSchema,
			MethodName:     tc.method,
			Signature:      m.Sig(),
			SelectorHex:    toHex(m.Id()),
			InputArgs:      inArgs,
			EncodedHex:     toHex(encoded),
			UnpackedValues: unpackedJSON,
			RepackedHex:    toHex(repackedFull),
			RoundtripExact: bytes.Equal(encoded, repackedFull),
		})
	}

	// 3. PR #339 / PL-8 Canonical vs Non-Canonical Padding & Trailing Bytes Edge Cases
	// Executed against REAL vm/abi, embedded.CheckNoTrailingBytes, AND vm.Supervisor.ApplyBlock!
	seed := make([]byte, ed25519.SeedSize)
	seed[0] = 42
	priv := ed25519.NewKeyFromSeed(seed)
	pub := priv.Public().(ed25519.PublicKey)
	userAddr := types.PubKeyToAddress(pub)
	frontier := &nom.Momentum{
		Hash:   types.HexToHashPanic("01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900"),
		Height: 1,
	}

	prevSporkAddr := types.SporkAddress
	sporkAddrCopy := userAddr
	types.SporkAddress = &sporkAddrCopy
	defer func() { types.SporkAddress = prevSporkAddr }()

	runSupervisorApply := func(dynamicPlasma bool, to types.Address, zts types.ZenonTokenStandard, amount *big.Int, data []byte) error {
		tenK := new(big.Int).Mul(big.NewInt(100000), big.NewInt(constants.Decimals))
		acctStore := account.NewAccountStore(userAddr, db.NewMemDB())
		common.DealWithErr(acctStore.SetBalance(types.ZnnTokenStandard, tenK))
		common.DealWithErr(acctStore.SetBalance(types.QsrTokenStandard, tenK))
		chainStub := &oracleSupChain{
			momentumStore: &oracleSupMomentumStore{frontier: frontier},
			accountStore:  acctStore,
			cacheStore: &oracleSupCache{
				dynamicPlasma: dynamicPlasma,
				fusedQsr:      new(big.Int).Mul(constants.FuseMinAmount, big.NewInt(100)),
			},
		}
		sup := vm.NewSupervisor(chainStub, nil)
		b := &nom.AccountBlock{
			Version:              1,
			ChainIdentifier:      1,
			BlockType:            nom.BlockTypeUserSend,
			Address:              userAddr,
			ToAddress:            to,
			Amount:               new(big.Int).Set(amount),
			TokenStandard:        zts,
			MomentumAcknowledged: frontier.Identifier(),
			Height:               1,
			Data:                 append([]byte(nil), data...),
			FusedPlasma:          constants.EmbeddedWDoubleResponse + uint64(len(data))*constants.ABByteDataPlasma,
		}
		b.Hash = b.ComputeHash()
		b.PublicKey = append([]byte(nil), pub...)
		b.Signature = ed25519.Sign(priv, b.Hash.Bytes())
		_, err := sup.ApplyBlock(b)
		return err
	}

	fuseCanon := definition.ABIPlasma.PackMethodPanic(definition.FuseMethodName, userAddr)
	fuseNonCanonPad := append([]byte(nil), fuseCanon...)
	fuseNonCanonPad[4] = 0x01 // dirty byte in 12-byte left padding of address
	fuseTrailing := append(append([]byte(nil), fuseCanon...), 0x00)

	stakeCanon := definition.ABIStake.PackMethodPanic(definition.StakeMethodName, int64(constants.StakeTimeMinSec))
	stakeNonCanonPad := append([]byte(nil), stakeCanon...)
	stakeNonCanonPad[4] = 0x01 // dirty upper byte in 24-byte left padding of int64 (positive)
	stakeTrailing := append(append([]byte(nil), stakeCanon...), 0xaa, 0xbb)

	sporkCanon := definition.ABISpork.PackMethodPanic(definition.SporkCreateMethodName, "alpha-spork", "desc")
	// Dirty byte in right-padding of "alpha-spork" string word (after 11 bytes of string data)
	sporkDirtyRightPad := append([]byte(nil), sporkCanon...)
	// Layout: 4B selector + 32B off1(64) + 32B off2(128) + 32B len1(11) + 32B "alpha-spork\0.." (offset 4+96=100; byte 100+11 = 111 is first right-pad byte)
	sporkDirtyRightPad[111] = 0xff

	// Reordered dynamic tails (non-canonical offsets pointing to swapped string tails, exact same total byte length!)
	sporkSwappedTails := make([]byte, len(sporkCanon))
	copy(sporkSwappedTails[:4], sporkCanon[:4])
	// off1 -> 128 (second tail), off2 -> 64 (first tail)
	copy(sporkSwappedTails[4:36], abiWord(128))
	copy(sporkSwappedTails[36:68], abiWord(64))
	// put tail2 at offset 64 (bytes 68..132) and tail1 at offset 128 (bytes 132..196)
	copy(sporkSwappedTails[68:132], sporkCanon[132:196])
	copy(sporkSwappedTails[132:196], sporkCanon[68:132])

	depositCanon := definition.ABIPillars.PackMethodPanic(definition.DepositQsrMethodName)
	depositTrailing := append(append([]byte(nil), depositCanon...), 0x00)

	// Non-canonical left padding on TokenStandard (Token.Mint(tokenStandard, amount, receiveAddress))
	mintCanon := definition.ABIToken.PackMethodPanic(definition.MintMethodName, types.ZnnTokenStandard, big.NewInt(100), userAddr)
	mintNonCanonZtsPad := append([]byte(nil), mintCanon...)
	mintNonCanonZtsPad[4] = 0x7f // dirty byte in 22-byte left padding of 10-byte tokenStandard

	// Non-canonical uint8 padding on Htlc.Create (hashType uint8, keyMaxSize uint8)
	htlcCanon := definition.ABIHtlc.PackMethodPanic(
		definition.CreateHtlcMethodName,
		g.User2.Address,
		int64(1000000300),
		uint8(definition.HashTypeSHA3),
		uint8(32),
		types.NewHash([]byte("secret")).Bytes(),
	)
	htlcNonCanonU8Pad := append([]byte(nil), htlcCanon...)
	// arg 0 = address (4..36), arg 1 = int64 (36..68), arg 2 = uint8 (68..100) -> byte 68 is high pad byte
	htlcNonCanonU8Pad[68] = 0x05

	paddingSpecs := []struct {
		name        string
		desc        string
		contract    string
		addr        types.Address
		contractABI abi.ABIContract
		method      string
		input       []byte
		canonical   []byte
		zts         types.ZenonTokenStandard
		amount      *big.Int
	}{
		{
			"plasma_fuse_canonical",
			"Canonical Plasma.Fuse(address) encoding passes both pre- and post-DP",
			"Plasma", types.PlasmaContract, definition.ABIPlasma, definition.FuseMethodName,
			fuseCanon, fuseCanon, types.QsrTokenStandard, constants.FuseMinAmount,
		},
		{
			"plasma_fuse_noncanonical_address_left_padding",
			"PR #339 / PL-8: non-zero byte in 12-byte address left padding; raw unpack succeeds & CheckNoTrailingBytes passes (same len), but ValidateSendBlock repacks and Supervisor rejects with ErrABHashInvalid",
			"Plasma", types.PlasmaContract, definition.ABIPlasma, definition.FuseMethodName,
			fuseNonCanonPad, fuseCanon, types.QsrTokenStandard, constants.FuseMinAmount,
		},
		{
			"plasma_fuse_trailing_zero_byte",
			"Trailing 0x00 byte past canonical Plasma.Fuse: pre-DP rejected by repack hash mismatch (ErrABHashInvalid), post-DP rejected earlier by CheckNoTrailingBytes (ErrABDataTrailingBytes)",
			"Plasma", types.PlasmaContract, definition.ABIPlasma, definition.FuseMethodName,
			fuseTrailing, fuseCanon, types.QsrTokenStandard, constants.FuseMinAmount,
		},
		{
			"stake_noncanonical_int64_left_padding",
			"Non-zero upper byte in positive int64 word: raw readInteger reads lower 8 bytes only, repack zeroes upper 24 bytes -> ErrABHashInvalid",
			"Stake", types.StakeContract, definition.ABIStake, definition.StakeMethodName,
			stakeNonCanonPad, stakeCanon, types.ZnnTokenStandard, constants.StakeMinAmount,
		},
		{
			"stake_trailing_bytes",
			"Trailing 2 bytes past canonical Stake.Stake(int64): pre-DP ErrABHashInvalid, post-DP ErrABDataTrailingBytes",
			"Stake", types.StakeContract, definition.ABIStake, definition.StakeMethodName,
			stakeTrailing, stakeCanon, types.ZnnTokenStandard, constants.StakeMinAmount,
		},
		{
			"spork_create_dirty_string_right_padding",
			"Dirty 0xff byte in right-padding of dynamic string word: same total length so CheckNoTrailingBytes passes, repack zeroes right-pad -> ErrABHashInvalid",
			"Spork", types.SporkContract, definition.ABISpork, definition.SporkCreateMethodName,
			sporkDirtyRightPad, sporkCanon, types.ZeroTokenStandard, big.NewInt(0),
		},
		{
			"spork_create_swapped_dynamic_tails",
			"Valid ABI offsets pointing to swapped string tails (same total length): raw unpack decodes identically, CheckNoTrailingBytes passes, repack restores canonical tail order -> ErrABHashInvalid",
			"Spork", types.SporkContract, definition.ABISpork, definition.SporkCreateMethodName,
			sporkSwappedTails, sporkCanon, types.ZeroTokenStandard, big.NewInt(0),
		},
		{
			"pillar_deposit_empty_method_trailing_byte",
			"Empty-argument method DepositQsr() with 1 trailing byte: UnpackEmptyMethod rejects directly, post-DP CheckNoTrailingBytes also rejects",
			"Pillar", types.PillarContract, definition.ABIPillars, definition.DepositQsrMethodName,
			depositTrailing, depositCanon, types.QsrTokenStandard, big.NewInt(1),
		},
		{
			"token_mint_noncanonical_zts_left_padding",
			"Dirty byte in 22-byte left-padding of 10-byte tokenStandard word: raw unpack reads last 10 bytes, repack zeroes upper bytes -> ErrABHashInvalid",
			"Token", types.TokenContract, definition.ABIToken, definition.MintMethodName,
			mintNonCanonZtsPad, mintCanon, types.ZeroTokenStandard, big.NewInt(0),
		},
		{
			"htlc_create_noncanonical_uint8_left_padding",
			"Dirty byte in 31-byte left-padding of uint8 word: raw unpack reads last byte, repack zeroes upper bytes -> ErrABHashInvalid",
			"Htlc", types.HtlcContract, definition.ABIHtlc, definition.CreateHtlcMethodName,
			htlcNonCanonU8Pad, htlcCanon, types.ZnnTokenStandard, big.NewInt(100),
		},
	}

	ctxPre := &oracleTrailCtx{dpEnforced: false}
	ctxPost := &oracleTrailCtx{dpEnforced: true}

	for _, ps := range paddingSpecs {
		m := ps.contractABI.Methods[ps.method]
		var unpackOK bool
		var unpackErr error
		var repackedHex string
		if len(m.Inputs) == 0 {
			unpackErr = ps.contractABI.UnpackEmptyMethod(ps.method, ps.input)
			unpackOK = unpackErr == nil
			if unpackOK {
				repackedHex = toHex(m.Id())
			}
		} else {
			vals, err := m.Inputs.UnpackValues(ps.input[4:])
			unpackErr = err
			unpackOK = err == nil
			if unpackOK {
				rp, err := m.Inputs.Pack(vals...)
				if err != nil {
					panic(err)
				}
				repackedHex = toHex(append(append([]byte(nil), m.Id()...), rp...))
			}
		}

		trailPre := embedded.CheckNoTrailingBytes(ctxPre, ps.addr, ps.input)
		trailPost := embedded.CheckNoTrailingBytes(ctxPost, ps.addr, ps.input)
		supPre := runSupervisorApply(false, ps.addr, ps.zts, ps.amount, ps.input)
		supPost := runSupervisorApply(true, ps.addr, ps.zts, ps.amount, ps.input)

		out.PaddingCanonical = append(out.PaddingCanonical, ABIPaddingEdgeVector{
			Name:                     ps.name,
			Description:              ps.desc,
			ContractName:             ps.contract,
			ContractAddress:          ps.addr.String(),
			MethodName:               ps.method,
			InputHex:                 toHex(ps.input),
			CanonicalHex:             toHex(ps.canonical),
			RawUnpackOK:              unpackOK,
			RawUnpackError:           errStr(unpackErr),
			RepackedHex:              repackedHex,
			CheckNoTrailingPreDP:     errStr(trailPre),
			CheckNoTrailingPostDP:    errStr(trailPost),
			SupervisorApplyPreDPErr:  errStr(supPre),
			SupervisorApplyPostDPErr: errStr(supPost),
		})
	}

	// 4. Aliased dynamic array cases (issue #269)
	const aliasABIJSON = `[
		{"type":"function","name":"strings","inputs":[{"name":"v","type":"string[]"}]},
		{"type":"function","name":"blobs","inputs":[{"name":"v","type":"bytes[]"}]}
	]`
	aliasContract := abi.JSONToABIContract(strings.NewReader(aliasABIJSON))
	payload96 := bytes.Repeat([]byte{'y'}, 96)
	for _, ac := range []struct {
		name   string
		method string
		n      int
	}{
		{"strings_single_canonical", "strings", 1},
		{"strings_two_aliased_within_bound_ok", "strings", 2},
		{"strings_three_aliased_exceeds_bound_rejected", "strings", 3},
		{"blobs_two_aliased_within_bound_ok", "blobs", 2},
		{"blobs_three_aliased_exceeds_bound_rejected", "blobs", 3},
	} {
		raw := append(append([]byte(nil), aliasContract.Methods[ac.method].Id()...), buildAliasedArray(ac.n, payload96)...)
		var err error
		if ac.method == "strings" {
			var outStrs []string
			err = aliasContract.UnpackMethod(&outStrs, ac.method, raw)
		} else {
			var outBlobs [][]byte
			err = aliasContract.UnpackMethod(&outBlobs, ac.method, raw)
		}
		out.AliasedArrayCases = append(out.AliasedArrayCases, ABIAliasedCase{
			Name:       ac.name,
			MethodName: ac.method,
			NumElems:   ac.n,
			PayloadLen: len(payload96),
			InputHex:   toHex(raw),
			Valid:      err == nil,
			Error:      errStr(err),
		})
	}

	// 5. Invalid decode cases (bad bool words, truncated inputs, unknown selector, empty input)
	// Token.IssueToken has bool args (arg 6 = isMintable, arg 7 = isBurnable, arg 8 = isUtility)
	issueCanon := definition.ABIToken.PackMethodPanic(
		definition.IssueMethodName,
		"Tok", "TOK", "tok.org",
		big.NewInt(100), big.NewInt(1000), uint8(8),
		true, true, false,
	)
	issueBadBoolVal2 := append([]byte(nil), issueCanon...)
	// arg 6 starts at 4 + 6*32 = 196; last byte is 227
	issueBadBoolVal2[227] = 0x02

	issueBadBoolHighByte := append([]byte(nil), issueCanon...)
	issueBadBoolHighByte[196] = 0x01 // non-zero in word[:31]

	// Out-of-bounds dynamic offset in Spork.CreateSpork
	sporkBadOffset := append([]byte(nil), sporkCanon...)
	copy(sporkBadOffset[4:36], abiWord(9999))

	invalidCases := []struct {
		name          string
		contractName  string
		contractABI   abi.ABIContract
		method        string
		isEmptyMethod bool
		input         []byte
	}{
		{"empty_bytes", "Plasma", definition.ABIPlasma, definition.FuseMethodName, false, []byte{}},
		{"selector_only_for_nonempty_method", "Plasma", definition.ABIPlasma, definition.FuseMethodName, false, fuseCanon[:4]},
		{"truncated_word_35_bytes", "Plasma", definition.ABIPlasma, definition.FuseMethodName, false, fuseCanon[:35]},
		{"wrong_selector", "Plasma", definition.ABIPlasma, definition.FuseMethodName, false, append([]byte{0xde, 0xad, 0xbe, 0xef}, fuseCanon[4:]...)},
		{"empty_method_short_3_bytes", "Pillar", definition.ABIPillars, definition.DepositQsrMethodName, true, depositCanon[:3]},
		{"empty_method_trailing_byte", "Pillar", definition.ABIPillars, definition.DepositQsrMethodName, true, depositTrailing},
		{"bad_bool_value_2", "Token", definition.ABIToken, definition.IssueMethodName, false, issueBadBoolVal2},
		{"bad_bool_dirty_high_byte", "Token", definition.ABIToken, definition.IssueMethodName, false, issueBadBoolHighByte},
		{"dynamic_offset_out_of_bounds", "Spork", definition.ABISpork, definition.SporkCreateMethodName, false, sporkBadOffset},
	}

	for _, ic := range invalidCases {
		var err error
		if ic.isEmptyMethod {
			err = ic.contractABI.UnpackEmptyMethod(ic.method, ic.input)
		} else {
			if len(ic.input) <= 4 {
				var dummy types.Address
				err = ic.contractABI.UnpackMethod(&dummy, ic.method, ic.input)
			} else if m, mErr := ic.contractABI.MethodById(ic.input[:4]); mErr != nil || m.Name != ic.method {
				var dummy types.Address
				err = ic.contractABI.UnpackMethod(&dummy, ic.method, ic.input)
			} else {
				_, err = m.Inputs.UnpackValues(ic.input[4:])
			}
		}
		if err == nil {
			panic(fmt.Sprintf("expected invalid decode error for %s", ic.name))
		}
		out.InvalidDecodeCases = append(out.InvalidDecodeCases, ABIInvalidDecodeCase{
			Name:          ic.name,
			ContractName:  ic.contractName,
			MethodName:    ic.method,
			IsEmptyMethod: ic.isEmptyMethod,
			InputHex:      toHex(ic.input),
			Error:         err.Error(),
		})
	}

	// 6. C1 Non-UTF-8 ABI `string` method & storage vectors (Go string preserves raw arbitrary bytes)
	populateNonUTF8ABIVectors(out)

	return out
}

func populateNonUTF8ABIVectors(out *ABIVectors) {
	out.NonUTF8MethodCases = []ABINonUTF8MethodCase{}
	out.NonUTF8StorageCases = []ABINonUTF8StorageCase{}

	nonUTF8NameBytes := []byte{0xff, 0xfe, 0x61}
	nonUTF8Name := string(nonUTF8NameBytes)
	nonUTF8DescBytes := []byte{0x80}
	nonUTF8Desc := string(nonUTF8DescBytes)
	nonUTF8PhaseDescBytes := []byte{0x80, 0xc3, 0x28}
	nonUTF8PhaseDesc := string(nonUTF8PhaseDescBytes)

	projID := types.NewHash([]byte("non-utf8-project-id"))
	phaseID := types.NewHash([]byte("non-utf8-phase-1"))
	projURL := "https://zenon.network/project"
	phaseURL := "https://zenon.network/phase-1"
	znnProj := new(big.Int).Mul(big.NewInt(100), big.NewInt(constants.Decimals))
	qsrProj := new(big.Int).Mul(big.NewInt(1000), big.NewInt(constants.Decimals))
	znnPhase := new(big.Int).Mul(big.NewInt(50), big.NewInt(constants.Decimals))
	qsrPhase := new(big.Int).Mul(big.NewInt(500), big.NewInt(constants.Decimals))

	// 6a. Accelerator.CreateProject with non-UTF-8 name & description
	cpEncoded := definition.ABIAccelerator.PackMethodPanic(
		definition.CreateProjectMethodName,
		nonUTF8Name,
		nonUTF8Desc,
		projURL,
		znnProj,
		qsrProj,
	)
	cpParam := new(definition.AcceleratorParam)
	if err := definition.ABIAccelerator.UnpackMethod(cpParam, definition.CreateProjectMethodName, cpEncoded); err != nil {
		panic(fmt.Sprintf("UnpackMethod CreateProject non-UTF-8: %v", err))
	}
	if !bytes.Equal([]byte(cpParam.Name), nonUTF8NameBytes) || !bytes.Equal([]byte(cpParam.Description), nonUTF8DescBytes) {
		panic("CreateProject non-UTF-8 bytes altered on unpack")
	}
	cpBlock := &nom.AccountBlock{
		Address:       g.User1.Address,
		ToAddress:     types.AcceleratorContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        new(big.Int).Set(constants.ProjectCreationAmount),
		Data:          append([]byte(nil), cpEncoded...),
	}
	cpValErr := (&implementation.CreateProjectMethod{MethodName: definition.CreateProjectMethodName}).ValidateSendBlock(cpBlock)
	if cpValErr != nil {
		panic(fmt.Sprintf("CreateProject ValidateSendBlock failed on non-UTF-8: %v", cpValErr))
	}
	if !bytes.Equal(cpBlock.Data, cpEncoded) {
		panic("CreateProject ValidateSendBlock repack altered canonical non-UTF-8 calldata")
	}
	out.NonUTF8MethodCases = append(out.NonUTF8MethodCases, ABINonUTF8MethodCase{
		Name:                   "accelerator_create_project_non_utf8",
		ContractName:           "Accelerator",
		MethodName:             definition.CreateProjectMethodName,
		RawNameHex:             toHex(nonUTF8NameBytes),
		RawDescriptionHex:      toHex(nonUTF8DescBytes),
		Url:                    projURL,
		ZnnFundsNeededDec:      znnProj.String(),
		QsrFundsNeededDec:      qsrProj.String(),
		EncodedHex:             toHex(cpEncoded),
		UnpackedRawNameHex:     toHex([]byte(cpParam.Name)),
		UnpackedRawDescHex:     toHex([]byte(cpParam.Description)),
		ValidateSendBlockError: errStr(cpValErr),
		RepackedHex:            toHex(cpBlock.Data),
	})

	// 6b. Accelerator.AddPhase with non-UTF-8 name & description
	apEncoded := definition.ABIAccelerator.PackMethodPanic(
		definition.AddPhaseMethodName,
		projID,
		nonUTF8Name,
		nonUTF8PhaseDesc,
		phaseURL,
		znnPhase,
		qsrPhase,
	)
	apParam := new(definition.AcceleratorParam)
	if err := definition.ABIAccelerator.UnpackMethod(apParam, definition.AddPhaseMethodName, apEncoded); err != nil {
		panic(fmt.Sprintf("UnpackMethod AddPhase non-UTF-8: %v", err))
	}
	if apParam.Id != projID || !bytes.Equal([]byte(apParam.Name), nonUTF8NameBytes) || !bytes.Equal([]byte(apParam.Description), nonUTF8PhaseDescBytes) {
		panic("AddPhase non-UTF-8 bytes altered on unpack")
	}
	apBlock := &nom.AccountBlock{
		Address:       g.User1.Address,
		ToAddress:     types.AcceleratorContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        big.NewInt(0),
		Data:          append([]byte(nil), apEncoded...),
	}
	apValErr := (&implementation.AddPhaseMethod{MethodName: definition.AddPhaseMethodName}).ValidateSendBlock(apBlock)
	if apValErr != nil {
		panic(fmt.Sprintf("AddPhase ValidateSendBlock failed on non-UTF-8: %v", apValErr))
	}
	if !bytes.Equal(apBlock.Data, apEncoded) {
		panic("AddPhase ValidateSendBlock repack altered canonical non-UTF-8 calldata")
	}
	out.NonUTF8MethodCases = append(out.NonUTF8MethodCases, ABINonUTF8MethodCase{
		Name:                   "accelerator_add_phase_non_utf8",
		ContractName:           "Accelerator",
		MethodName:             definition.AddPhaseMethodName,
		IdHex:                  projID.String(),
		RawNameHex:             toHex(nonUTF8NameBytes),
		RawDescriptionHex:      toHex(nonUTF8PhaseDescBytes),
		Url:                    phaseURL,
		ZnnFundsNeededDec:      znnPhase.String(),
		QsrFundsNeededDec:      qsrPhase.String(),
		EncodedHex:             toHex(apEncoded),
		UnpackedRawNameHex:     toHex([]byte(apParam.Name)),
		UnpackedRawDescHex:     toHex([]byte(apParam.Description)),
		ValidateSendBlockError: errStr(apValErr),
		RepackedHex:            toHex(apBlock.Data),
	})

	// 6c. Common.VoteByName with non-UTF-8 pillar name
	voteVal := uint8(definition.VoteYes)
	vnEncoded := definition.ABICommon.PackMethodPanic(
		definition.VoteByNameMethodName,
		projID,
		nonUTF8Name,
		voteVal,
	)
	vnParam := new(definition.PillarVote)
	if err := definition.ABICommon.UnpackMethod(vnParam, definition.VoteByNameMethodName, vnEncoded); err != nil {
		panic(fmt.Sprintf("UnpackMethod VoteByName non-UTF-8: %v", err))
	}
	if vnParam.Id != projID || !bytes.Equal([]byte(vnParam.Name), nonUTF8NameBytes) || vnParam.Vote != voteVal {
		panic("VoteByName non-UTF-8 bytes altered on unpack")
	}
	vnBlock := &nom.AccountBlock{
		Address:       g.Pillar1.Address,
		ToAddress:     types.AcceleratorContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        big.NewInt(0),
		Data:          append([]byte(nil), vnEncoded...),
	}
	vnValErr := (&implementation.VoteByNameMethod{MethodName: definition.VoteByNameMethodName}).ValidateSendBlock(vnBlock)
	if vnValErr != nil {
		panic(fmt.Sprintf("VoteByName ValidateSendBlock failed on non-UTF-8: %v", vnValErr))
	}
	if !bytes.Equal(vnBlock.Data, vnEncoded) {
		panic("VoteByName ValidateSendBlock repack altered canonical non-UTF-8 calldata")
	}
	out.NonUTF8MethodCases = append(out.NonUTF8MethodCases, ABINonUTF8MethodCase{
		Name:                   "common_vote_by_name_non_utf8",
		ContractName:           "Common",
		MethodName:             definition.VoteByNameMethodName,
		IdHex:                  projID.String(),
		RawNameHex:             toHex(nonUTF8NameBytes),
		Vote:                   &voteVal,
		EncodedHex:             toHex(vnEncoded),
		UnpackedRawNameHex:     toHex([]byte(vnParam.Name)),
		ValidateSendBlockError: errStr(vnValErr),
		RepackedHex:            toHex(vnBlock.Data),
	})

	// 6d. Stored definition.Project with non-UTF-8 name & description (Save + GetProjectEntry + Go json.Marshal lossy UTF-8)
	mem := db.NewMemDB()
	proj := &definition.Project{
		Id:                  projID,
		Owner:               g.User1.Address,
		Name:                nonUTF8Name,
		Description:         nonUTF8Desc,
		Url:                 projURL,
		ZnnFundsNeeded:      znnProj,
		QsrFundsNeeded:      qsrProj,
		CreationTimestamp:   1700000000,
		LastUpdateTimestamp: 1700000100,
		Status:              definition.VotingStatus,
		PhaseIds:            []types.Hash{phaseID},
	}
	proj.Save(mem)
	projKey := proj.Key()
	projRawVal, err := mem.Get(projKey)
	if err != nil {
		panic(err)
	}
	projRT, err := definition.GetProjectEntry(mem, projID)
	if err != nil {
		panic(fmt.Sprintf("GetProjectEntry non-UTF-8: %v", err))
	}
	if !bytes.Equal([]byte(projRT.Name), nonUTF8NameBytes) || !bytes.Equal([]byte(projRT.Description), nonUTF8DescBytes) {
		panic("GetProjectEntry non-UTF-8 bytes altered on roundtrip")
	}
	projStatus := proj.Status
	out.NonUTF8StorageCases = append(out.NonUTF8StorageCases, ABINonUTF8StorageCase{
		Name:                "accelerator_project_non_utf8",
		Kind:                "project",
		IdHex:               proj.Id.String(),
		Owner:               proj.Owner.String(),
		RawNameHex:          toHex(nonUTF8NameBytes),
		RawDescriptionHex:   toHex(nonUTF8DescBytes),
		Url:                 proj.Url,
		ZnnFundsNeededDec:   proj.ZnnFundsNeeded.String(),
		QsrFundsNeededDec:   proj.QsrFundsNeeded.String(),
		CreationTimestamp:   proj.CreationTimestamp,
		LastUpdateTimestamp: proj.LastUpdateTimestamp,
		Status:              &projStatus,
		PhaseIdsHex:         []string{phaseID.String()},
		StorageKeyHex:       toHex(projKey),
		StorageValueHex:     toHex(projRawVal),
		RoundtripRawNameHex: toHex([]byte(projRT.Name)),
		RoundtripRawDescHex: toHex([]byte(projRT.Description)),
		LossyJSON:           mustJSONString(projRT),
	})

	// 6e. Stored definition.PillarVote with non-UTF-8 pillar name (Save + GetPillarVote + SHA3-256 raw-byte Key + lossy JSON)
	pv := &definition.PillarVote{
		Id:   projID,
		Name: nonUTF8Name,
		Vote: voteVal,
	}
	pv.Save(mem)
	pvKey := pv.Key()
	pvRawVal, err := mem.Get(pvKey)
	if err != nil {
		panic(err)
	}
	pvRT, err := definition.GetPillarVote(mem, projID, nonUTF8Name)
	if err != nil || pvRT == nil {
		panic(fmt.Sprintf("GetPillarVote non-UTF-8: %v", err))
	}
	if !bytes.Equal([]byte(pvRT.Name), nonUTF8NameBytes) {
		panic("GetPillarVote non-UTF-8 bytes altered on roundtrip")
	}
	out.NonUTF8StorageCases = append(out.NonUTF8StorageCases, ABINonUTF8StorageCase{
		Name:                "common_pillar_vote_non_utf8",
		Kind:                "pillar_vote",
		IdHex:               pv.Id.String(),
		RawNameHex:          toHex(nonUTF8NameBytes),
		PhaseIdsHex:         []string{},
		Vote:                &voteVal,
		StorageKeyHex:       toHex(pvKey),
		StorageValueHex:     toHex(pvRawVal),
		RoundtripRawNameHex: toHex([]byte(pvRT.Name)),
		LossyJSON:           mustJSONString(pvRT),
	})
}
