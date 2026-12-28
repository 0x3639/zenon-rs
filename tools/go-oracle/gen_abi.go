package main

import (
	"bytes"
	"crypto/ed25519"
	"encoding/binary"
	"fmt"
	"maps"
	"math"
	"math/big"
	"reflect"
	"slices"
	"sort"
	"strings"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/codec/abi"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/accelerator"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/htlc"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/liquidity"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/pillar"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/ptlc"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/sentinel"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/stake"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/swap"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/token"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
	"github.com/0x3639/go-zenon-v1/internal/vm/verifier"
	"github.com/0x3639/go-zenon-v1/internal/vm/vmerr"
)

const (
	abiWordSize = 32
	oneCoin     = 100_000_000
)

type ABIVectors struct {
	Meta                VectorMeta               `json:"meta"`
	Contracts           []ABIContractVector      `json:"contracts"`
	TypeEdgeCases       []ABITypeEdgeVector      `json:"type_edge_cases"`
	PaddingCanonical    []ABIPaddingEdgeVector   `json:"padding_and_canonical_edge_cases"`
	AliasedArrayCases   []ABIAliasedCase         `json:"aliased_dynamic_array_cases"`
	InvalidDecodeCases  []ABIInvalidDecodeCase   `json:"invalid_decode_cases"`
	InvalidVariables    []ABIInvalidVariableCase `json:"invalid_variable_cases"`
	NonUTF8MethodCases  []ABINonUTF8MethodCase   `json:"non_utf8_method_cases"`
	NonUTF8StorageCases []ABINonUTF8StorageCase  `json:"non_utf8_storage_cases"`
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
	Name                     string  `json:"name"`
	Description              string  `json:"description"`
	ContractName             string  `json:"contract_name"`
	ContractAddress          string  `json:"contract_address"`
	MethodName               string  `json:"method_name"`
	InputHex                 string  `json:"input_hex"`
	CanonicalHex             string  `json:"canonical_hex"`
	RawUnpackOK              bool    `json:"raw_unpack_ok"`
	RawUnpackError           *string `json:"raw_unpack_error,omitempty"`
	RepackedHex              string  `json:"repacked_hex,omitempty"`
	CheckNoTrailingPreDP     *string `json:"check_no_trailing_pre_dp_err,omitempty"`
	CheckNoTrailingPostDP    *string `json:"check_no_trailing_post_dp_err,omitempty"`
	SupervisorApplyPreDPErr  *string `json:"supervisor_apply_pre_dp_err,omitempty"`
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

type ABIInvalidVariableCase struct {
	Name         string `json:"name"`
	ContractName string `json:"contract_name"`
	VariableName string `json:"variable_name"`
	InputHex     string `json:"input_hex"`
	Error        string `json:"error"`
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

// seedArgName returns the argument name the sample values are derived from. v1 renamed two
// arguments; the old name keeps the inputs of these vectors stable.
func seedArgName(name string) string {
	switch name {
	case "pillarName":
		return "name"
	case "guardiansAddress":
		return "guardians"
	}
	return name
}

// synthesizeABIArg produces a deterministic, realistic Go value matching t.
func synthesizeABIArg(t abi.Type, seed int, argName string) interface{} {
	sampleAddrs := []types.Address{
		User1.Address,
		User2.Address,
		User3.Address,
		Pillar1.Address,
		Pillar2.Address,
		Spork.Address,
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
		arr := reflect.New(t.GoType()).Elem()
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
		slice := reflect.MakeSlice(t.GoType(), n, n)
		for i := 0; i < n; i++ {
			v := synthesizeABIArg(*t.Elem, seed*10+i+1, argName)
			slice.Index(i).Set(reflect.ValueOf(v))
		}
		return slice.Interface()
	case abi.ArrayTy:
		arr := reflect.New(t.GoType()).Elem()
		for i := 0; i < t.Size; i++ {
			v := synthesizeABIArg(*t.Elem, seed*10+i+1, argName)
			arr.Index(i).Set(reflect.ValueOf(v))
		}
		return arr.Interface()
	default:
		panic(fmt.Sprintf("cannot synthesize abi.Type %v", t))
	}
}

// checkNoTrailingBytes is the check vm.ApplySend runs once DynamicPlasmaSpork is active.
func checkNoTrailingBytes(method abi.Method, data []byte) error {
	if trailing, err := abi.HasTrailingBytes(&method, data); err == nil && trailing {
		return vmerr.ErrABDataTrailingBytes
	}
	return nil
}

// projectJSON and pillarVoteJSON carry the JSON names of the stored entries. v1 has no JSON
// form for them; what the vector pins is how Go renders strings that are not valid UTF-8.
type projectJSON struct {
	Id                  types.Hash    `json:"id"`
	Owner               types.Address `json:"owner"`
	Name                string        `json:"name"`
	Description         string        `json:"description"`
	Url                 string        `json:"url"`
	ZnnFundsNeeded      *big.Int      `json:"znnFundsNeeded"`
	QsrFundsNeeded      *big.Int      `json:"qsrFundsNeeded"`
	CreationTimestamp   int64         `json:"creationTimestamp"`
	LastUpdateTimestamp int64         `json:"lastUpdateTimestamp"`
	Status              uint8         `json:"status"`
	PhaseIds            []types.Hash  `json:"PhaseIds"`
}

type pillarVoteJSON struct {
	Id   types.Hash `json:"id"`
	Name string     `json:"name"`
	Vote uint8      `json:"vote"`
}

func selectorOf(m abi.Method) []byte {
	id := m.Id()
	return id[:]
}

func selectorHex(m abi.Method) string { return toHex(selectorOf(m)) }

func abiWord(n int) []byte {
	b := make([]byte, abiWordSize)
	binary.BigEndian.PutUint64(b[abiWordSize-8:], uint64(n))
	return b
}

func abiPadToWord(b []byte) []byte {
	padded := make([]byte, (len(b)+abiWordSize-1)/abiWordSize*abiWordSize)
	copy(padded, b)
	return padded
}

func buildAliasedArray(n int, payload []byte) []byte {
	var enc []byte
	enc = append(enc, abiWord(abiWordSize)...)
	enc = append(enc, abiWord(n)...)
	for i := 0; i < n; i++ {
		enc = append(enc, abiWord(n*abiWordSize)...)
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
		abi  abi.ABI
	}{
		{"Accelerator", types.AcceleratorContract, accelerator.ABI()},
		{"Bridge", types.BridgeContract, bridge.ABI()},
		{"Htlc", types.HtlcContract, htlc.ABI()},
		{"Liquidity", types.LiquidityContract, liquidity.ABI()},
		{"Pillar", types.PillarContract, pillar.ABI()},
		{"Plasma", types.PlasmaContract, plasma.ABI()},
		{"Ptlc", types.PtlcContract, ptlc.ABI()},
		{"Sentinel", types.SentinelContract, sentinel.ABI()},
		{"Spork", types.SporkContract, spork.ABI()},
		{"Stake", types.StakeContract, stake.ABI()},
		{"Swap", types.SwapContract, swap.ABI()},
		{"Token", types.TokenContract, token.ABI()},
	}

	for cIdx, spec := range contractSpecs {
		cv := ABIContractVector{
			Name:    spec.name,
			Address: spec.addr.String(),
		}

		// Methods sorted by name
		methodNames := make([]string, 0, len(spec.abi.Methods)+1)
		for name := range spec.abi.Methods {
			methodNames = append(methodNames, name)
		}
		if spec.name == "Bridge" {
			// v1 does not declare SetRedeemDelay; its slot keeps the argument seeds of the others.
			methodNames = append(methodNames, "SetRedeemDelay")
		}
		sort.Strings(methodNames)

		for mIdx, mName := range methodNames {
			m, declared := spec.abi.Methods[mName]
			if !declared {
				continue
			}
			inputs := make([]ABIArgSpec, len(m.Inputs))
			argsGo := make([]interface{}, len(m.Inputs))
			argsJSON := make([]ABIArgValue, len(m.Inputs))

			for aIdx, inp := range m.Inputs {
				inputs[aIdx] = ABIArgSpec{Name: inp.Name, Type: inp.Type.String()}
				v := synthesizeABIArg(inp.Type, cIdx*100+mIdx*10+aIdx+1, seedArgName(inp.Name))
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
				SelectorHex: selectorHex(m),
				Inputs:      inputs,
				Args:        argsJSON,
				EncodedHex:  toHex(encoded),
				ArgsOnlyHex: toHex(encoded[4:]),
			})
		}

		// Variables sorted by name
		variables := maps.Clone(spec.abi.Variables)
		// These two are layouts of signed bridge messages, not storage.
		delete(variables, "haltMessage")
		delete(variables, "changeTssMessage")
		if spec.name == "Liquidity" {
			// v1 keeps the shared entry in the common ABI only.
			variables["securityInfo"] = abi_common.CommonABI().Variables["securityInfo"]
		}
		varNames := slices.Sorted(maps.Keys(variables))

		for vIdx, vName := range varNames {
			vSpec := variables[vName]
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
			encoded, err := vSpec.Inputs.Pack(argsGo...)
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
	edgeABI := must(abi.JSON(strings.NewReader(edgeSchema)))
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
			[]interface{}{uint8(255), uint32(math.MaxUint32), uint64(math.MaxUint64), maxU256, int64(math.MinInt64), bigP255m1()},
		},
		{
			"zenon_types_nonzero_true",
			"ZenonTypes",
			[]interface{}{User1.Address, types.ZnnTokenStandard, types.NewHash([]byte("zenon")), true},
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
		repackedFull := append(selectorOf(m), repackedArgs...)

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
			SelectorHex:    selectorHex(m),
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

	params := common.AlphanetParams().WithGenesis(1_000_000_000, userAddr)
	registry := supervisor.NewFullRegistry(params)
	allSporks := uint8(supervisor.NumSporkVariants - 1)
	hundredK := common.FromUint64(100_000 * oneCoin)

	runSupervisorApply := func(dynamicPlasma bool, to types.Address, zts types.ZenonTokenStandard, amount common.Uint256, data []byte) error {
		// Sporks never count at height 1, so the block is anchored at height 2.
		c := newStateChain(params)
		defer c.close()
		c.commit(&nom.Momentum{Version: 1, TimestampUnix: 1_000_000_000}, func(ms *chain.MomentumStore) {
			seedBalance(ms, userAddr, types.ZnnTokenStandard, hundredK)
			seedBalance(ms, userAddr, types.QsrTokenStandard, hundredK)
			seedFusedQsr(ms, userAddr, common.FromUint64(100*pow.FuseMinAmount))
			for _, id := range []types.Hash{types.AcceleratorSpork, types.BridgeAndLiquiditySpork, types.HtlcSpork, types.PtlcSpork} {
				seedActiveSpork(ms, id, 2)
			}
			if dynamicPlasma {
				seedActiveSpork(ms, types.DynamicPlasmaSpork, 2)
			}
		})
		frontier := c.commit(&nom.Momentum{Version: 1, TimestampUnix: 1_000_000_010}, nil)

		b := &nom.AccountBlock{
			Version:              1,
			ChainIdentifier:      1,
			BlockType:            nom.BlockTypeUserSend,
			Address:              userAddr,
			ToAddress:            to,
			Amount:               amount,
			TokenStandard:        zts,
			MomentumAcknowledged: frontier.Identifier(),
			Height:               1,
			Data:                 bytes.Clone(data),
			FusedPlasma:          pow.EmbeddedWDoubleResponsePlasma + uint64(len(data))*pow.ABByteDataPlasma,
			PublicKey:            pub,
		}
		b.Hash = b.ComputeHash()
		b.Signature = ed25519.Sign(priv, b.Hash[:])
		sup := supervisor.NewSupervisor(supervisor.SupervisorConfig{Registry: registry, Params: params, ChainCache: c.chainCache})
		_, err := sup.ApplyBlock(verifier.NewPoolContext(c.momentums, c.accounts, params), b, supervisor.DefaultApplyOptions())
		return err
	}

	fuseCanon := must(plasma.ABI().PackMethod("Fuse", userAddr))
	fuseNonCanonPad := append([]byte(nil), fuseCanon...)
	fuseNonCanonPad[4] = 0x01 // dirty byte in 12-byte left padding of address
	fuseTrailing := append(append([]byte(nil), fuseCanon...), 0x00)

	stakeCanon := must(stake.ABI().PackMethod("Stake", params.Config().StakeTimeMinSec))
	stakeNonCanonPad := append([]byte(nil), stakeCanon...)
	stakeNonCanonPad[4] = 0x01 // dirty upper byte in 24-byte left padding of int64 (positive)
	stakeTrailing := append(append([]byte(nil), stakeCanon...), 0xaa, 0xbb)

	sporkCanon := must(spork.ABI().PackMethod("CreateSpork", "alpha-spork", "desc"))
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

	depositCanon := must(pillar.ABI().PackMethod("DepositQsr"))
	depositTrailing := append(append([]byte(nil), depositCanon...), 0x00)

	// Non-canonical left padding on TokenStandard (Token.Mint(tokenStandard, amount, receiveAddress))
	mintCanon := must(token.ABI().PackMethod("Mint", types.ZnnTokenStandard, big.NewInt(100), userAddr))
	mintNonCanonZtsPad := append([]byte(nil), mintCanon...)
	mintNonCanonZtsPad[4] = 0x7f // dirty byte in 22-byte left padding of 10-byte tokenStandard

	// Non-canonical uint8 padding on Htlc.Create (hashType uint8, keyMaxSize uint8)
	secretHash := types.NewHash([]byte("secret"))
	htlcCanon := must(htlc.ABI().PackMethod(
		"Create",
		User2.Address,
		int64(1000000300),
		uint8(0), /* SHA3 */
		uint8(32),
		secretHash[:],
	))
	htlcNonCanonU8Pad := append([]byte(nil), htlcCanon...)
	// arg 0 = address (4..36), arg 1 = int64 (36..68), arg 2 = uint8 (68..100) -> byte 68 is high pad byte
	htlcNonCanonU8Pad[68] = 0x05

	paddingSpecs := []struct {
		name        string
		desc        string
		contract    string
		addr        types.Address
		contractABI abi.ABI
		method      string
		input       []byte
		canonical   []byte
		zts         types.ZenonTokenStandard
		amount      common.Uint256
	}{
		{
			"plasma_fuse_canonical",
			"Canonical Plasma.Fuse(address) encoding passes both pre- and post-DP",
			"Plasma", types.PlasmaContract, plasma.ABI(), "Fuse",
			fuseCanon, fuseCanon, types.QsrTokenStandard, common.FromUint64(pow.FuseMinAmount),
		},
		{
			"plasma_fuse_noncanonical_address_left_padding",
			"PR #339 / PL-8: non-zero byte in 12-byte address left padding; raw unpack succeeds & CheckNoTrailingBytes passes (same len), but ValidateSendBlock repacks and Supervisor rejects with ErrABHashInvalid",
			"Plasma", types.PlasmaContract, plasma.ABI(), "Fuse",
			fuseNonCanonPad, fuseCanon, types.QsrTokenStandard, common.FromUint64(pow.FuseMinAmount),
		},
		{
			"plasma_fuse_trailing_zero_byte",
			"Trailing 0x00 byte past canonical Plasma.Fuse: pre-DP rejected by repack hash mismatch (ErrABHashInvalid), post-DP rejected earlier by CheckNoTrailingBytes (ErrABDataTrailingBytes)",
			"Plasma", types.PlasmaContract, plasma.ABI(), "Fuse",
			fuseTrailing, fuseCanon, types.QsrTokenStandard, common.FromUint64(pow.FuseMinAmount),
		},
		{
			"stake_noncanonical_int64_left_padding",
			"Non-zero upper byte in positive int64 word: raw readInteger reads lower 8 bytes only, repack zeroes upper 24 bytes -> ErrABHashInvalid",
			"Stake", types.StakeContract, stake.ABI(), "Stake",
			stakeNonCanonPad, stakeCanon, types.ZnnTokenStandard, params.Config().StakeMinZnnAmount,
		},
		{
			"stake_trailing_bytes",
			"Trailing 2 bytes past canonical Stake.Stake(int64): pre-DP ErrABHashInvalid, post-DP ErrABDataTrailingBytes",
			"Stake", types.StakeContract, stake.ABI(), "Stake",
			stakeTrailing, stakeCanon, types.ZnnTokenStandard, params.Config().StakeMinZnnAmount,
		},
		{
			"spork_create_dirty_string_right_padding",
			"Dirty 0xff byte in right-padding of dynamic string word: same total length so CheckNoTrailingBytes passes, repack zeroes right-pad -> ErrABHashInvalid",
			"Spork", types.SporkContract, spork.ABI(), "CreateSpork",
			sporkDirtyRightPad, sporkCanon, types.ZeroTokenStandard, common.FromUint64(0),
		},
		{
			"spork_create_swapped_dynamic_tails",
			"Valid ABI offsets pointing to swapped string tails (same total length): raw unpack decodes identically, CheckNoTrailingBytes passes, repack restores canonical tail order -> ErrABHashInvalid",
			"Spork", types.SporkContract, spork.ABI(), "CreateSpork",
			sporkSwappedTails, sporkCanon, types.ZeroTokenStandard, common.FromUint64(0),
		},
		{
			"pillar_deposit_empty_method_trailing_byte",
			"Empty-argument method DepositQsr() with 1 trailing byte: UnpackEmptyMethod rejects directly, post-DP CheckNoTrailingBytes also rejects",
			"Pillar", types.PillarContract, pillar.ABI(), "DepositQsr",
			depositTrailing, depositCanon, types.QsrTokenStandard, common.FromUint64(1),
		},
		{
			"token_mint_noncanonical_zts_left_padding",
			"Dirty byte in 22-byte left-padding of 10-byte tokenStandard word: raw unpack reads last 10 bytes, repack zeroes upper bytes -> ErrABHashInvalid",
			"Token", types.TokenContract, token.ABI(), "Mint",
			mintNonCanonZtsPad, mintCanon, types.ZeroTokenStandard, common.FromUint64(0),
		},
		{
			"htlc_create_noncanonical_uint8_left_padding",
			"Dirty byte in 31-byte left-padding of uint8 word: raw unpack reads last byte, repack zeroes upper bytes -> ErrABHashInvalid",
			"Htlc", types.HtlcContract, htlc.ABI(), "Create",
			htlcNonCanonU8Pad, htlcCanon, types.ZnnTokenStandard, common.FromUint64(100),
		},
	}

	for _, ps := range paddingSpecs {
		m := ps.contractABI.Methods[ps.method]
		var unpackOK bool
		var unpackErr error
		var repackedHex string
		if len(m.Inputs) == 0 {
			unpackErr = ps.contractABI.UnpackEmptyMethod(ps.method, ps.input)
			unpackOK = unpackErr == nil
			if unpackOK {
				repackedHex = selectorHex(m)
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
				repackedHex = toHex(append(selectorOf(m), rp...))
			}
		}

		trailErr := checkNoTrailingBytes(m, ps.input)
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
			CheckNoTrailingPreDP:     errStr(trailErr),
			CheckNoTrailingPostDP:    errStr(trailErr),
			SupervisorApplyPreDPErr:  errStr(supPre),
			SupervisorApplyPostDPErr: errStr(supPost),
		})
	}

	// 4. Aliased dynamic array cases (issue #269)
	const aliasABIJSON = `[
		{"type":"function","name":"strings","inputs":[{"name":"v","type":"string[]"}]},
		{"type":"function","name":"blobs","inputs":[{"name":"v","type":"bytes[]"}]}
	]`
	aliasContract := must(abi.JSON(strings.NewReader(aliasABIJSON)))
	payload96 := bytes.Repeat([]byte{'y'}, 96)
	for _, ac := range []struct {
		name   string
		method string
		n      int
		patch  func(args []byte)
	}{
		{"strings_single_canonical", "strings", 1, nil},
		{"strings_two_aliased_within_bound_ok", "strings", 2, nil},
		{"strings_three_aliased_exceeds_bound_rejected", "strings", 3, nil},
		{"blobs_two_aliased_within_bound_ok", "blobs", 2, nil},
		{"blobs_three_aliased_exceeds_bound_rejected", "blobs", 3, nil},
		// One element: the arguments are the array offset, its size, the element offset (relative to
		// the size's end), the element length and the payload.
		{"strings_element_offset_out_of_bounds", "strings", 1, func(args []byte) { copy(args[64:96], abiWord(9999)) }},
		{"strings_element_offset_one_too_high", "strings", 1, func(args []byte) { copy(args[64:96], abiWord(129)) }},
		{"strings_element_longer_than_input", "strings", 1, func(args []byte) { copy(args[96:128], abiWord(120)) }},
		{"strings_element_one_byte_too_long", "strings", 1, func(args []byte) { copy(args[96:128], abiWord(97)) }},
	} {
		raw := append(selectorOf(aliasContract.Methods[ac.method]), buildAliasedArray(ac.n, payload96)...)
		if ac.patch != nil {
			ac.patch(raw[4:])
		}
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
	issueCanon := must(token.ABI().PackMethod(
		"IssueToken",
		"Tok", "TOK", "tok.org",
		big.NewInt(100), big.NewInt(1000), uint8(8),
		true, true, false,
	))
	issueBadBoolVal2 := append([]byte(nil), issueCanon...)
	// arg 6 starts at 4 + 6*32 = 196; last byte is 227
	issueBadBoolVal2[227] = 0x02

	issueBadBoolHighByte := append([]byte(nil), issueCanon...)
	issueBadBoolHighByte[196] = 0x01 // non-zero in word[:31]

	// Out-of-bounds dynamic offset in Spork.CreateSpork
	sporkBadOffset := append([]byte(nil), sporkCanon...)
	copy(sporkBadOffset[4:36], abiWord(9999))
	// The last word that could hold a length starts 32 bytes before the end.
	sporkOffsetOneTooHigh := append([]byte(nil), sporkCanon...)
	copy(sporkOffsetOneTooHigh[4:36], abiWord(len(sporkCanon)-4-32+1))

	sporkOffsetHigh := append([]byte(nil), sporkCanon...)
	sporkOffsetHigh[4] = 0x01
	sporkOffsetAboveInt64 := append([]byte(nil), sporkCanon...)
	sporkOffsetAboveInt64[4+24] = 0x80
	sporkStringTooLong := append([]byte(nil), sporkCanon...)
	copy(sporkStringTooLong[4+64:4+96], abiWord(9999))
	sporkStringOneTooLong := append([]byte(nil), sporkCanon...)
	copy(sporkStringOneTooLong[4+64:4+96], abiWord(len(sporkCanon)-4-96+1))
	ptlcBytesTooLong := must(ptlc.ABI().PackMethod("Unlock", types.NewHash([]byte("ptlc")), []byte{1, 2, 3}))
	copy(ptlcBytesTooLong[4+64:4+96], abiWord(9999))
	guardiansTooMany := must(bridge.ABI().PackMethod("NominateGuardians", []types.Address{User1.Address}))
	copy(guardiansTooMany[4+32:4+64], abiWord(9999))
	guardiansOneTooMany := append([]byte(nil), guardiansTooMany...)
	copy(guardiansOneTooMany[4+32:4+64], abiWord(2))

	invalidCases := []struct {
		name          string
		contractName  string
		contractABI   abi.ABI
		method        string
		isEmptyMethod bool
		input         []byte
	}{
		{"empty_bytes", "Plasma", plasma.ABI(), "Fuse", false, []byte{}},
		{"selector_only_for_nonempty_method", "Plasma", plasma.ABI(), "Fuse", false, fuseCanon[:4]},
		{"truncated_word_35_bytes", "Plasma", plasma.ABI(), "Fuse", false, fuseCanon[:35]},
		{"wrong_selector", "Plasma", plasma.ABI(), "Fuse", false, append([]byte{0xde, 0xad, 0xbe, 0xef}, fuseCanon[4:]...)},
		{"empty_method_short_3_bytes", "Pillar", pillar.ABI(), "DepositQsr", true, depositCanon[:3]},
		{"empty_method_trailing_byte", "Pillar", pillar.ABI(), "DepositQsr", true, depositTrailing},
		{"bad_bool_value_2", "Token", token.ABI(), "IssueToken", false, issueBadBoolVal2},
		{"bad_bool_dirty_high_byte", "Token", token.ABI(), "IssueToken", false, issueBadBoolHighByte},
		{"dynamic_offset_out_of_bounds", "Spork", spork.ABI(), "CreateSpork", false, sporkBadOffset},
		{"dynamic_offset_one_too_high", "Spork", spork.ABI(), "CreateSpork", false, sporkOffsetOneTooHigh},
		{"dynamic_offset_above_uint64", "Spork", spork.ABI(), "CreateSpork", false, sporkOffsetHigh},
		{"dynamic_offset_above_int64", "Spork", spork.ABI(), "CreateSpork", false, sporkOffsetAboveInt64},
		{"string_longer_than_input", "Spork", spork.ABI(), "CreateSpork", false, sporkStringTooLong},
		{"string_one_byte_too_long", "Spork", spork.ABI(), "CreateSpork", false, sporkStringOneTooLong},
		{"bytes_longer_than_input", "Ptlc", ptlc.ABI(), "Unlock", false, ptlcBytesTooLong},
		{"array_longer_than_input", "Bridge", bridge.ABI(), "NominateGuardians", false, guardiansTooMany},
		{"array_one_element_too_long", "Bridge", bridge.ABI(), "NominateGuardians", false, guardiansOneTooMany},
		{"unknown_method", "Plasma", plasma.ABI(), "NoSuchMethod", false, fuseCanon},
		{"unknown_empty_method", "Plasma", plasma.ABI(), "NoSuchMethod", true, fuseCanon},
		{"empty_method_read_as_nonempty", "Pillar", pillar.ABI(), "DepositQsr", false, depositCanon},
		{"nonempty_method_read_as_empty", "Plasma", plasma.ABI(), "Fuse", true, fuseCanon},
		{"empty_method_wrong_selector", "Pillar", pillar.ABI(), "DepositQsr", true, []byte{0xde, 0xad, 0xbe, 0xef}},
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

	fusedAmount := must(plasma.ABI().PackVariable("fusedAmount", big.NewInt(1)))
	for _, c := range []struct {
		name, variable string
		input          []byte
	}{
		{"empty_value", "fusedAmount", nil},
		{"truncated_value", "fusedAmount", fusedAmount[:31]},
		{"unknown_variable", "noSuchVariable", fusedAmount},
	} {
		var values []any
		err := plasma.ABI().UnpackVariable(&values, c.variable, c.input)
		if err == nil {
			panic("expected invalid variable error for " + c.name)
		}
		out.InvalidVariables = append(out.InvalidVariables, ABIInvalidVariableCase{
			Name: c.name, ContractName: "Plasma", VariableName: c.variable, InputHex: toHex(c.input), Error: err.Error(),
		})
	}

	// 6. C1 Non-UTF-8 ABI `string` method & storage vectors (Go string preserves raw arbitrary bytes)
	populateNonUTF8ABIVectors(out, params, registry, allSporks)

	return out
}

func populateNonUTF8ABIVectors(out *ABIVectors, params *common.ProtocolParams, registry *supervisor.ContractRegistry, sporkMask uint8) {
	validateSend := func(b *nom.AccountBlock) error {
		return must(registry.GetMethod(sporkMask, b.ToAddress, b.Data)).ValidateSendBlock(b)
	}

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
	znnProj := new(big.Int).Mul(big.NewInt(100), big.NewInt(oneCoin))
	qsrProj := new(big.Int).Mul(big.NewInt(1000), big.NewInt(oneCoin))
	znnPhase := new(big.Int).Mul(big.NewInt(50), big.NewInt(oneCoin))
	qsrPhase := new(big.Int).Mul(big.NewInt(500), big.NewInt(oneCoin))

	// 6a. Accelerator.CreateProject with non-UTF-8 name & description
	cpEncoded := must(accelerator.ABI().PackMethod(
		"CreateProject",
		nonUTF8Name,
		nonUTF8Desc,
		projURL,
		znnProj,
		qsrProj,
	))
	cpParam := new(accelerator.CreateProjectParam)
	if err := accelerator.ABI().UnpackMethod(cpParam, "CreateProject", cpEncoded); err != nil {
		panic(fmt.Sprintf("UnpackMethod CreateProject non-UTF-8: %v", err))
	}
	if !bytes.Equal([]byte(cpParam.Name), nonUTF8NameBytes) || !bytes.Equal([]byte(cpParam.Description), nonUTF8DescBytes) {
		panic("CreateProject non-UTF-8 bytes altered on unpack")
	}
	cpBlock := &nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.AcceleratorContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        params.Config().AcceleratorProjectCreationFeeZnn,
		Data:          append([]byte(nil), cpEncoded...),
	}
	cpValErr := validateSend(cpBlock)
	if cpValErr != nil {
		panic(fmt.Sprintf("CreateProject ValidateSendBlock failed on non-UTF-8: %v", cpValErr))
	}
	if !bytes.Equal(cpBlock.Data, cpEncoded) {
		panic("CreateProject ValidateSendBlock repack altered canonical non-UTF-8 calldata")
	}
	out.NonUTF8MethodCases = append(out.NonUTF8MethodCases, ABINonUTF8MethodCase{
		Name:                   "accelerator_create_project_non_utf8",
		ContractName:           "Accelerator",
		MethodName:             "CreateProject",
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
	apEncoded := must(accelerator.ABI().PackMethod(
		"AddPhase",
		projID,
		nonUTF8Name,
		nonUTF8PhaseDesc,
		phaseURL,
		znnPhase,
		qsrPhase,
	))
	apParam := new(accelerator.PhaseParam)
	if err := accelerator.ABI().UnpackMethod(apParam, "AddPhase", apEncoded); err != nil {
		panic(fmt.Sprintf("UnpackMethod AddPhase non-UTF-8: %v", err))
	}
	if apParam.Id != projID || !bytes.Equal([]byte(apParam.Name), nonUTF8NameBytes) || !bytes.Equal([]byte(apParam.Description), nonUTF8PhaseDescBytes) {
		panic("AddPhase non-UTF-8 bytes altered on unpack")
	}
	apBlock := &nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.AcceleratorContract,
		TokenStandard: types.ZnnTokenStandard,

		Data: append([]byte(nil), apEncoded...),
	}
	apValErr := validateSend(apBlock)
	if apValErr != nil {
		panic(fmt.Sprintf("AddPhase ValidateSendBlock failed on non-UTF-8: %v", apValErr))
	}
	if !bytes.Equal(apBlock.Data, apEncoded) {
		panic("AddPhase ValidateSendBlock repack altered canonical non-UTF-8 calldata")
	}
	out.NonUTF8MethodCases = append(out.NonUTF8MethodCases, ABINonUTF8MethodCase{
		Name:                   "accelerator_add_phase_non_utf8",
		ContractName:           "Accelerator",
		MethodName:             "AddPhase",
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

	// 6c. VoteByName with non-UTF-8 pillar name. v1 declares it in the accelerator ABI; the vector
	// keeps the shared-ABI contract name.
	voteVal := uint8(0) /* yes */
	vnEncoded := must(accelerator.ABI().PackMethod(
		"VoteByName",
		projID,
		nonUTF8Name,
		voteVal,
	))
	vnParam := new(accelerator.VoteByNameParam)
	if err := accelerator.ABI().UnpackMethod(vnParam, "VoteByName", vnEncoded); err != nil {
		panic(fmt.Sprintf("UnpackMethod VoteByName non-UTF-8: %v", err))
	}
	if vnParam.Id != projID || !bytes.Equal([]byte(vnParam.PillarName), nonUTF8NameBytes) || vnParam.Vote != voteVal {
		panic("VoteByName non-UTF-8 bytes altered on unpack")
	}
	vnBlock := &nom.AccountBlock{
		Address:       Pillar1.Address,
		ToAddress:     types.AcceleratorContract,
		TokenStandard: types.ZnnTokenStandard,

		Data: append([]byte(nil), vnEncoded...),
	}
	vnValErr := validateSend(vnBlock)
	if vnValErr != nil {
		panic(fmt.Sprintf("VoteByName ValidateSendBlock failed on non-UTF-8: %v", vnValErr))
	}
	if !bytes.Equal(vnBlock.Data, vnEncoded) {
		panic("VoteByName ValidateSendBlock repack altered canonical non-UTF-8 calldata")
	}
	out.NonUTF8MethodCases = append(out.NonUTF8MethodCases, ABINonUTF8MethodCase{
		Name:                   "common_vote_by_name_non_utf8",
		ContractName:           "Common",
		MethodName:             "VoteByName",
		IdHex:                  projID.String(),
		RawNameHex:             toHex(nonUTF8NameBytes),
		Vote:                   &voteVal,
		EncodedHex:             toHex(vnEncoded),
		UnpackedRawNameHex:     toHex([]byte(vnParam.PillarName)),
		ValidateSendBlockError: errStr(vnValErr),
		RepackedHex:            toHex(vnBlock.Data),
	})

	// 6d. Stored accelerator.Project with non-UTF-8 name & description (Save + GetProject + Go json.Marshal lossy UTF-8)
	c := newStateChain(params)
	defer c.close()
	c.commit(&nom.Momentum{Version: 1, TimestampUnix: 1_000_000_000}, nil)
	ms, release := c.momentums.GetFrontierMomentumStore()
	defer release()
	vmCtx := supervisor.NewAccountVmContext(supervisor.AccountVmContextConfig{
		Address: types.AcceleratorContract, MomentumStore: ms, Params: params,
	})
	defer vmCtx.Release()
	proj := &accelerator.Project{
		Id:                  projID,
		Owner:               User1.Address,
		Name:                nonUTF8Name,
		Description:         nonUTF8Desc,
		Url:                 projURL,
		ZnnFundsNeeded:      bigToU256(znnProj),
		QsrFundsNeeded:      bigToU256(qsrProj),
		CreationTimestamp:   1700000000,
		LastUpdateTimestamp: 1700000100,
		Status:              0, // voting
		PhaseIds:            []types.Hash{phaseID},
	}
	mustNoErr(accelerator.SaveProject(vmCtx, proj))
	projKey := accelerator.ProjectKey(projID)
	projRawVal := must(vmCtx.GetStorage(projKey[:]))
	projRT := must(accelerator.GetProject(vmCtx, projID))
	if !bytes.Equal([]byte(projRT.Name), nonUTF8NameBytes) || !bytes.Equal([]byte(projRT.Description), nonUTF8DescBytes) {
		panic("GetProject non-UTF-8 bytes altered on roundtrip")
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
		StorageKeyHex:       toHex(projKey[:]),
		StorageValueHex:     toHex(projRawVal),
		RoundtripRawNameHex: toHex([]byte(projRT.Name)),
		RoundtripRawDescHex: toHex([]byte(projRT.Description)),
		LossyJSON: mustJSONString(projectJSON{
			projRT.Id, projRT.Owner, projRT.Name, projRT.Description, projRT.Url, projRT.ZnnFundsNeeded.ToBigInt(), projRT.QsrFundsNeeded.ToBigInt(),
			projRT.CreationTimestamp, projRT.LastUpdateTimestamp, projRT.Status, projRT.PhaseIds,
		}),
	})

	// 6e. Stored abi_common.PillarVote with non-UTF-8 pillar name (Save + GetPillarVote + SHA3-256 raw-byte Key + lossy JSON)
	pv := &abi_common.PillarVote{
		Id:   projID,
		Name: nonUTF8Name,
		Vote: voteVal,
	}
	mustNoErr(abi_common.SavePillarVote(vmCtx, pv))
	pvKey := abi_common.PillarVoteKey(projID, nonUTF8Name)
	pvRawVal := must(vmCtx.GetStorage(pvKey[:]))
	pvRT := must(abi_common.GetPillarVote(vmCtx, projID, nonUTF8Name))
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
		StorageKeyHex:       toHex(pvKey[:]),
		StorageValueHex:     toHex(pvRawVal),
		RoundtripRawNameHex: toHex([]byte(pvRT.Name)),
		LossyJSON:           mustJSONString(pillarVoteJSON(*pvRT)),
	})
}
