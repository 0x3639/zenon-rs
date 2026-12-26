package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/big"
	"sort"

	"github.com/0x3639/go-zenon-v1/internal/codec/proto"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/consensus/election"
	"github.com/0x3639/go-zenon-v1/internal/consensus/points"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/ptlc"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/vmerr"
)

type CryptoTypesVectors struct {
	Meta                      VectorMeta                   `json:"meta"`
	Hashes                    []HashVector                 `json:"hashes"`
	ZeroHash                  ZeroHashVector               `json:"zero_hash"`
	HashParseCases            []HashParseCase              `json:"hash_parse_cases"`
	HashDeProtoBad            []DeProtoInvalidCase         `json:"hash_deproto_invalid_cases"`
	ZeroAddress               AddressVector                `json:"zero_address"`
	EmbeddedAddresses         []EmbeddedAddressVector      `json:"embedded_addresses"`
	CommunitySpork            AddressVector                `json:"community_spork_address"`
	PubKeyToAddress           []PubKeyAddressVector        `json:"pubkey_to_address"`
	AddressParseCases         []AddressParseCase           `json:"address_parse_cases"`
	AddressDeProtoBad         []DeProtoInvalidCase         `json:"address_deproto_invalid_cases"`
	TokenConstants            []TokenConstantVector        `json:"token_constants"`
	TokenDerived              []TokenDerivedVector         `json:"token_derived"`
	TokenParseCases           []TokenParseCase             `json:"token_parse_cases"`
	HashHeights               []HashHeightVector           `json:"hash_heights"`
	AccountHeaders            []AccountHeaderVector        `json:"account_headers"`
	ImplementedSporks         []ImplementedSporkVector     `json:"implemented_sporks"`
	SporkEntries              []SporkEntryVector           `json:"spork_entries"`
	PillarDelegations         []PillarDelegationVector     `json:"pillar_delegations"`
	PillarSortCase            PillarSortVector             `json:"pillar_sort_case"`
	PillarMergeReduce         PillarMergeReduceVector      `json:"pillar_merge_reduce_case"`
	ElectionDataCases         []ElectionDataVector         `json:"election_data_cases"`
	ConsensusPoints           []ConsensusPointVector       `json:"consensus_point_cases"`
	CommonBigIntBytes         []CommonBigIntBytesVector    `json:"common_bigint_bytes"`
	Secp256k1RecoverCases     []Secp256k1RecoverVector     `json:"secp256k1_recover_cases"`
	Secp256k1DecompressCases  []Secp256k1DecompressVector  `json:"secp256k1_decompress_cases"`
	Bip340SchnorrCases        []Bip340SchnorrVector        `json:"bip340_schnorr_cases"`
	Ed25519VerifyCases        []Ed25519VerifyVector        `json:"ed25519_verify_cases"`
	Ed25519PointLockCases     []Ed25519PointLockVector     `json:"ed25519_point_lock_cases"`
	Secp256k1PointScalarCases []Secp256k1PointScalarVector `json:"secp256k1_point_scalar_cases"`
	Base64StdCases            []Base64StdVector            `json:"base64_std_cases"`
	Bech32PadCases            []Bech32PadVector            `json:"bech32_pad_cases"`
}

type HashVector struct {
	Name          string   `json:"name"`
	InputsHex     []string `json:"inputs_hex"`
	SHA3_256Hex   string   `json:"sha3_256_hex"`
	Keccak256Hex  string   `json:"keccak256_hex"`
	SHA256Hex     string   `json:"sha256_hex"`
	TypesHashHex  string   `json:"types_hash_hex"`
	TypesHashJSON string   `json:"types_hash_json"`
	ProtoHex      string   `json:"proto_hex"`
}

type ZeroHashVector struct {
	Hex      string `json:"hex"`
	IsZero   bool   `json:"is_zero"`
	JSON     string `json:"json"`
	ProtoHex string `json:"proto_hex"`
}

type HashParseCase struct {
	Name      string  `json:"name"`
	Input     string  `json:"input"`
	Valid     bool    `json:"valid"`
	OutputHex string  `json:"output_hex,omitempty"`
	Error     *string `json:"error,omitempty"`
}

type DeProtoInvalidCase struct {
	Name     string `json:"name"`
	ProtoHex string `json:"proto_hex"`
	Error    string `json:"error"`
}

type AddressVector struct {
	Name        string `json:"name"`
	RawBytesHex string `json:"raw_bytes_hex"`
	Bech32      string `json:"bech32"`
	IsZero      bool   `json:"is_zero"`
	IsEmbedded  bool   `json:"is_embedded"`
	JSON        string `json:"json"`
	ProtoHex    string `json:"proto_hex"`
}

type EmbeddedAddressVector struct {
	Name              string `json:"name"`
	RawBytesHex       string `json:"raw_bytes_hex"`
	Bech32            string `json:"bech32"`
	IsEmbedded        bool   `json:"is_embedded"`
	InEmbeddedWUpdate bool   `json:"in_embedded_w_update"`
	JSON              string `json:"json"`
	ProtoHex          string `json:"proto_hex"`
}

type PubKeyAddressVector struct {
	Name        string `json:"name"`
	PubKeyHex   string `json:"pubkey_hex"`
	SHA3_256Hex string `json:"sha3_256_hex"`
	RawBytesHex string `json:"raw_bytes_hex"`
	Bech32      string `json:"bech32"`
	IsEmbedded  bool   `json:"is_embedded"`
	JSON        string `json:"json"`
	ProtoHex    string `json:"proto_hex"`
}

type AddressParseCase struct {
	Name        string  `json:"name"`
	Input       string  `json:"input"`
	Valid       bool    `json:"valid"`
	RawBytesHex string  `json:"raw_bytes_hex,omitempty"`
	Normalized  string  `json:"normalized,omitempty"`
	IsEmbedded  bool    `json:"is_embedded,omitempty"`
	Error       *string `json:"error,omitempty"`
}

type TokenConstantVector struct {
	Name        string `json:"name"`
	RawBytesHex string `json:"raw_bytes_hex"`
	Bech32      string `json:"bech32"`
	JSON        string `json:"json"`
}

type TokenDerivedVector struct {
	Name        string   `json:"name"`
	InputsHex   []string `json:"inputs_hex"`
	SHA3_256Hex string   `json:"sha3_256_hex"`
	RawBytesHex string   `json:"raw_bytes_hex"`
	Bech32      string   `json:"bech32"`
	JSON        string   `json:"json"`
}

type TokenParseCase struct {
	Name        string  `json:"name"`
	Input       string  `json:"input"`
	Valid       bool    `json:"valid"`
	RawBytesHex string  `json:"raw_bytes_hex,omitempty"`
	Normalized  string  `json:"normalized,omitempty"`
	Error       *string `json:"error,omitempty"`
}

type HashHeightVector struct {
	Name        string `json:"name"`
	HashHex     string `json:"hash_hex"`
	Height      uint64 `json:"height"`
	IsZero      bool   `json:"is_zero"`
	RawBytesHex string `json:"raw_bytes_hex"`
	ProtoHex    string `json:"proto_hex"`
	JSON        string `json:"json"`
}

type AccountHeaderVector struct {
	Name        string `json:"name"`
	Address     string `json:"address"`
	HashHex     string `json:"hash_hex"`
	Height      uint64 `json:"height"`
	RawBytesHex string `json:"raw_bytes_hex"`
	ProtoHex    string `json:"proto_hex"`
	JSON        string `json:"json"`
}

type ImplementedSporkVector struct {
	Name       string `json:"name"`
	SporkIdHex string `json:"spork_id_hex"`
}

type SporkEntryVector struct {
	Name              string `json:"name"`
	IdHex             string `json:"id_hex"`
	SporkName         string `json:"spork_name"`
	Description       string `json:"description"`
	Activated         bool   `json:"activated"`
	EnforcementHeight uint64 `json:"enforcement_height"`
	StorageKeyHex     string `json:"storage_key_hex"`
	ABIDataHex        string `json:"abi_data_hex"`
	JSON              string `json:"json"`
}

type PillarDelegationVector struct {
	Name        string `json:"name"`
	PillarName  string `json:"pillar_name"`
	Producing   string `json:"producing"`
	WeightDec   string `json:"weight_dec"`
	WeightBytes string `json:"weight_bytes_hex"`
	StringRepr  string `json:"string_repr"`
	ProtoHex    string `json:"proto_hex"`
	JSON        string `json:"json"`
}

type PillarSortItem struct {
	Name      string `json:"name"`
	Producing string `json:"producing"`
	WeightDec string `json:"weight_dec"`
}

type PillarSortVector struct {
	Input  []PillarSortItem `json:"input"`
	Sorted []PillarSortItem `json:"sorted"`
}

type BackerAmount struct {
	Address   string `json:"address"`
	AmountDec string `json:"amount_dec"`
}

type PillarMergeReduceVector struct {
	Divisor       int64          `json:"divisor"`
	MergedWeight  string         `json:"merged_weight_dec"`
	MergedBackers []BackerAmount `json:"merged_backers"`
	ReducedWeight string         `json:"reduced_weight_dec"`
	ReducedBacker []BackerAmount `json:"reduced_backers"`
}

type ElectionDataVector struct {
	Name        string           `json:"name"`
	Producers   []string         `json:"producers"`
	Delegations []PillarSortItem `json:"delegations"`
	ProtoHex    string           `json:"proto_hex"`
}

type ProducerDetailItem struct {
	Name        string `json:"name"`
	FactualNum  uint32 `json:"factual_num"`
	ExpectedNum uint32 `json:"expected_num"`
	WeightDec   string `json:"weight_dec"`
}

type ConsensusPointVector struct {
	Name        string               `json:"name"`
	PrevHashHex string               `json:"prev_hash_hex"`
	EndHashHex  string               `json:"end_hash_hex"`
	TotalWeight string               `json:"total_weight_dec"`
	Content     []ProducerDetailItem `json:"content"`
	ProtoHex    string               `json:"proto_hex"`
}

type CommonBigIntBytesVector struct {
	Name       string `json:"name"`
	IsNil      bool   `json:"is_nil"`
	ValueDec   string `json:"value_dec"`
	EncodedHex string `json:"encoded_hex"`
	DecodedDec string `json:"decoded_dec"`
}

type Secp256k1RecoverVector struct {
	Name                 string  `json:"name"`
	MsgHex               string  `json:"msg_hex"`
	SigHex               string  `json:"sig_hex"`
	Valid                bool    `json:"valid"`
	RecoveredPubKey65Hex string  `json:"recovered_pubkey_65_hex,omitempty"`
	Error                *string `json:"error,omitempty"`
}

type Secp256k1DecompressVector struct {
	Name                    string `json:"name"`
	CompressedHex           string `json:"compressed_hex"`
	Valid                   bool   `json:"valid"`
	UncompressedPaddedHex   string `json:"uncompressed_padded_hex,omitempty"`
	UncompressedUnpaddedHex string `json:"uncompressed_unpadded_hex,omitempty"`
	XLen                    int    `json:"x_len,omitempty"`
	YLen                    int    `json:"y_len,omitempty"`
}

type Bip340SchnorrVector struct {
	Name          string `json:"name"`
	MsgHex        string `json:"msg_hex"`
	PubKeyHex     string `json:"pubkey_hex"`
	SigHex        string `json:"sig_hex"`
	PubKeyValid   bool   `json:"pubkey_valid"`
	SigParseValid bool   `json:"sig_parse_valid"`
	VerifyValid   bool   `json:"verify_valid"`
}

type Ed25519VerifyVector struct {
	Name      string `json:"name"`
	PubKeyHex string `json:"pubkey_hex"`
	MsgHex    string `json:"msg_hex"`
	SigHex    string `json:"sig_hex"`
	Valid     bool   `json:"valid"`
}

type Ed25519PointLockVector struct {
	Name          string `json:"name"`
	PointLockHex  string `json:"point_lock_hex"`
	SetBytesValid bool   `json:"set_bytes_valid"`
	IsSmallOrder  bool   `json:"is_small_order"`
	Valid         bool   `json:"valid"`
}

type Secp256k1PointScalarVector struct {
	Name         string `json:"name"`
	PointLockHex string `json:"point_lock_hex"`
	ScalarHex    string `json:"scalar_hex"`
	Valid        bool   `json:"valid"`
}

type Base64StdVector struct {
	Name       string  `json:"name"`
	Input      string  `json:"input"`
	Valid      bool    `json:"valid"`
	DecodedHex string  `json:"decoded_hex,omitempty"`
	Reencoded  string  `json:"reencoded,omitempty"`
	Error      *string `json:"error,omitempty"`
}

type Bech32PadVector struct {
	Name        string  `json:"name"`
	Kind        string  `json:"kind"`
	SymbolCount int     `json:"symbol_count"`
	Input       string  `json:"input"`
	Valid       bool    `json:"valid"`
	RawBytesHex string  `json:"raw_bytes_hex,omitempty"`
	Normalized  string  `json:"normalized,omitempty"`
	Error       *string `json:"error,omitempty"`
}

func hashProtoHex(h types.Hash) string       { return toHex(nom.AppendHashProto(nil, h)) }
func addressProtoHex(a types.Address) string { return toHex(nom.AppendAddressProto(nil, a)) }

// bytesFieldProto encodes raw as proto3 bytes field 1 (omitted when empty), the layout of
// both HashProto and AddressProto.
func bytesFieldProto(raw []byte) []byte {
	if len(raw) == 0 {
		return nil
	}
	return proto.AppendTagBytes(nil, 1, raw)
}

func makeAddressVector(name string, addr types.Address) AddressVector {
	phex := addressProtoHex(addr)
	dec, err := nom.DecodeAddressProto(mustHex(phex))
	if err != nil || dec != addr {
		panic(fmt.Sprintf("address deproto mismatch for %s: %v", name, err))
	}
	return AddressVector{
		Name:        name,
		RawBytesHex: toHex(addr.Bytes()),
		Bech32:      addr.String(),
		IsZero:      addr.IsZero(),
		IsEmbedded:  types.IsEmbeddedAddress(addr),
		JSON:        mustJSONString(addr),
		ProtoHex:    phex,
	}
}

// sporkJSON is the JSON shape of rpcSporkInfo (internal/rpc/api_spork.go), which is unexported.
type sporkJSON struct {
	ID                string `json:"id"`
	Name              string `json:"name"`
	Description       string `json:"description"`
	Activated         bool   `json:"activated"`
	EnforcementHeight uint64 `json:"enforcementHeight"`
}

// pillarDelegationJSON keeps the json and string_repr fields of pillar_delegations alive;
// go-zenon-v1 never renders types.PillarDelegation as JSON or text.
type pillarDelegationJSON struct {
	Name      string
	Producing types.Address
	Weight    json.Number
}

func weightBytesHex(w common.Uint256) string {
	if w.IsZero() {
		return ""
	}
	return toHex(w.ToMinimalBytes())
}

func generateCryptoTypes() *CryptoTypesVectors {
	out := &CryptoTypesVectors{
		Meta: makeMeta("crypto_types"),
	}

	// 1. Hashes
	seq64 := make([]byte, 64)
	for i := range seq64 {
		seq64[i] = byte(i)
	}
	hashInputs := []struct {
		name  string
		parts [][]byte
	}{
		{"empty_no_args", nil},
		{"empty_single_slice", [][]byte{{}}},
		{"abc", [][]byte{[]byte("abc")}},
		{"zenon", [][]byte{[]byte("zenon")}},
		{"zero_32_bytes", [][]byte{make([]byte, 32)}},
		{"seq_00_to_3f", [][]byte{seq64}},
		{"multipart_hello_world", [][]byte{[]byte("hello"), []byte(" "), []byte("world")}},
		{"single_hello_world", [][]byte{[]byte("hello world")}},
	}
	for _, tc := range hashInputs {
		inHex := make([]string, len(tc.parts))
		var joined []byte
		for i, p := range tc.parts {
			inHex[i] = toHex(p)
			joined = append(joined, p...)
		}
		hSha3 := crypto.SHA3256(tc.parts...)
		hKeccak := crypto.Keccak256(tc.parts...)
		// go-zenon-v1 calls crypto/sha256 directly and has no wrapper of its own.
		hSha256 := sha256.Sum256(joined)
		th := types.NewHash(joined)
		if th != types.Hash(hSha3) {
			panic("types.NewHash != crypto.SHA3256")
		}
		phex := hashProtoHex(th)
		dec, err := nom.DecodeHashProto(mustHex(phex))
		if err != nil || dec != th {
			panic("DecodeHashProto roundtrip failed")
		}
		out.Hashes = append(out.Hashes, HashVector{
			Name:          tc.name,
			InputsHex:     inHex,
			SHA3_256Hex:   toHex(hSha3[:]),
			Keccak256Hex:  toHex(hKeccak[:]),
			SHA256Hex:     toHex(hSha256[:]),
			TypesHashHex:  th.String(),
			TypesHashJSON: mustJSONString(th),
			ProtoHex:      phex,
		})
	}

	// Zero hash
	zh := types.ZeroHash
	out.ZeroHash = ZeroHashVector{
		Hex:      zh.String(),
		IsZero:   zh.IsZero(),
		JSON:     mustJSONString(zh),
		ProtoHex: hashProtoHex(zh),
	}

	// Hash parse cases
	sampleHash := types.NewHash([]byte("zenon"))
	hashParseInputs := []struct {
		name  string
		input string
	}{
		{"valid_lowercase", sampleHash.String()},
		{"valid_uppercase", "00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF"},
		{"valid_zero", zh.String()},
		{"invalid_empty", ""},
		{"invalid_0x_prefix", "0x" + sampleHash.String()},
		{"invalid_too_short", sampleHash.String()[:62]},
		{"invalid_too_long", sampleHash.String() + "00"},
		{"invalid_non_hex", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"},
	}
	for _, tc := range hashParseInputs {
		h, err := types.HexToHash(tc.input)
		c := HashParseCase{
			Name:  tc.name,
			Input: tc.input,
			Valid: err == nil,
			Error: errStr(err),
		}
		if err == nil {
			c.OutputHex = h.String()
		}
		out.HashParseCases = append(out.HashParseCases, c)
	}

	// Hash DeProto invalid cases
	for _, bad := range []struct {
		name string
		raw  []byte
	}{
		{"empty_bytes", nil},
		{"31_bytes", make([]byte, 31)},
		{"33_bytes", make([]byte, 33)},
	} {
		raw := bytesFieldProto(bad.raw)
		_, err := nom.DecodeHashProto(raw)
		if err == nil {
			panic("expected DecodeHashProto error")
		}
		out.HashDeProtoBad = append(out.HashDeProtoBad, DeProtoInvalidCase{
			Name:     bad.name,
			ProtoHex: toHex(raw),
			Error:    err.Error(),
		})
	}

	// 2. Addresses
	out.ZeroAddress = makeAddressVector("ZeroAddress", types.ZeroAddress)
	out.CommunitySpork = makeAddressVector("CommunitySporkAddress", types.CommunitySporkAddress)

	wUpdateSet := map[types.Address]bool{}
	for _, a := range types.EmbeddedWUpdateList() {
		wUpdateSet[a] = true
	}
	embeddedSpecs := []struct {
		name string
		addr types.Address
	}{
		{"PlasmaContract", types.PlasmaContract},
		{"PillarContract", types.PillarContract},
		{"TokenContract", types.TokenContract},
		{"SentinelContract", types.SentinelContract},
		{"SwapContract", types.SwapContract},
		{"StakeContract", types.StakeContract},
		{"SporkContract", types.SporkContract},
		{"LiquidityContract", types.LiquidityContract},
		{"AcceleratorContract", types.AcceleratorContract},
		{"HtlcContract", types.HtlcContract},
		{"PtlcContract", types.PtlcContract},
		{"BridgeContract", types.BridgeContract},
	}
	for _, es := range embeddedSpecs {
		a := es.addr
		out.EmbeddedAddresses = append(out.EmbeddedAddresses, EmbeddedAddressVector{
			Name:              es.name,
			RawBytesHex:       toHex(a.Bytes()),
			Bech32:            a.String(),
			IsEmbedded:        types.IsEmbeddedAddress(a),
			InEmbeddedWUpdate: wUpdateSet[a],
			JSON:              mustJSONString(a),
			ProtoHex:          addressProtoHex(a),
		})
	}

	// PubKeyToAddress
	allFF := bytes.Repeat([]byte{0xff}, 32)
	pubCases := []struct {
		name string
		pub  []byte
	}{
		{"all_zeros_32", make([]byte, 32)},
		{"all_ff_32", allFF},
		{"mock_spork", Spork.Public},
		{"mock_pillar1", Pillar1.Public},
		{"mock_pillar2", Pillar2.Public},
		{"mock_user1", User1.Public},
		{"mock_user2", User2.Public},
	}
	for _, pc := range pubCases {
		addr := types.PubKeyToAddress(pc.pub)
		out.PubKeyToAddress = append(out.PubKeyToAddress, PubKeyAddressVector{
			Name:        pc.name,
			PubKeyHex:   toHex(pc.pub),
			SHA3_256Hex: types.NewHash(pc.pub).String(),
			RawBytesHex: toHex(addr.Bytes()),
			Bech32:      addr.String(),
			IsEmbedded:  types.IsEmbeddedAddress(addr),
			JSON:        mustJSONString(addr),
			ProtoHex:    addressProtoHex(addr),
		})
	}

	// Address parse cases
	addrParseInputs := []struct {
		name  string
		input string
	}{
		{"valid_user1", User1.Address.String()},
		{"valid_pillar_contract", types.PillarContract.String()},
		{"valid_zero_address", types.ZeroAddress.String()},
		{"valid_uppercase", "Z1QXEMDEDDEDXPYLLARXXXXXXXXXXXXXXXSY3FMG"},
		{"invalid_mixed_case", "Z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg"},
		{"invalid_bad_checksum", "z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmh"},
		{"invalid_wrong_hrp_zts", types.ZnnTokenStandard.String()},
		{"invalid_empty", ""},
		{"invalid_truncated", "z1qxemdedded"},
	}
	for _, tc := range addrParseInputs {
		a, err := types.ParseAddress(tc.input)
		c := AddressParseCase{
			Name:  tc.name,
			Input: tc.input,
			Valid: err == nil,
			Error: errStr(err),
		}
		if err == nil {
			c.RawBytesHex = toHex(a.Bytes())
			c.Normalized = a.String()
			c.IsEmbedded = types.IsEmbeddedAddress(a)
		}
		out.AddressParseCases = append(out.AddressParseCases, c)
	}

	// Address DeProto invalid cases
	for _, bad := range []struct {
		name string
		raw  []byte
	}{
		{"empty_bytes", nil},
		{"19_bytes", make([]byte, 19)},
		{"21_bytes", make([]byte, 21)},
	} {
		raw := bytesFieldProto(bad.raw)
		_, err := nom.DecodeAddressProto(raw)
		if err == nil {
			panic("expected DecodeAddressProto error")
		}
		out.AddressDeProtoBad = append(out.AddressDeProtoBad, DeProtoInvalidCase{
			Name:     bad.name,
			ProtoHex: toHex(raw),
			Error:    err.Error(),
		})
	}

	// 3. TokenStandards
	tokenConsts := []struct {
		name string
		zts  types.ZenonTokenStandard
	}{
		{"ZNN", types.ZnnTokenStandard},
		{"QSR", types.QsrTokenStandard},
		{"EMPTY", types.ZeroTokenStandard},
	}
	for _, tc := range tokenConsts {
		out.TokenConstants = append(out.TokenConstants, TokenConstantVector{
			Name:        tc.name,
			RawBytesHex: toHex(tc.zts.Bytes()),
			Bech32:      tc.zts.String(),
			JSON:        mustJSONString(tc.zts),
		})
	}

	tokenDeriveCases := []struct {
		name  string
		parts [][]byte
	}{
		{"empty", nil},
		{"znn_ascii", [][]byte{[]byte("znn")}},
		{"sample_send_hash", [][]byte{sampleHash.Bytes()}},
		{"multipart", [][]byte{User1.Address.Bytes(), binary.BigEndian.AppendUint64(nil, 42)}},
	}
	for _, tc := range tokenDeriveCases {
		inHex := make([]string, len(tc.parts))
		for i, p := range tc.parts {
			inHex[i] = toHex(p)
		}
		zts := types.NewZenonTokenStandard(tc.parts...)
		out.TokenDerived = append(out.TokenDerived, TokenDerivedVector{
			Name:        tc.name,
			InputsHex:   inHex,
			SHA3_256Hex: types.NewHash(tc.parts...).String(),
			RawBytesHex: toHex(zts.Bytes()),
			Bech32:      zts.String(),
			JSON:        mustJSONString(zts),
		})
	}

	ztsParseInputs := []struct {
		name  string
		input string
	}{
		{"valid_znn", types.ZnnTokenStandard.String()},
		{"valid_qsr", types.QsrTokenStandard.String()},
		{"valid_empty", types.ZeroTokenStandard.String()},
		{"valid_uppercase", "ZTS1ZNNXXXXXXXXXXXXX9Z4ULX"},
		{"invalid_bad_checksum", "zts1znnxxxxxxxxxxxxx9z4uly"},
		{"invalid_wrong_hrp_addr", User1.Address.String()},
		{"invalid_empty_string", ""},
	}
	for _, tc := range ztsParseInputs {
		z, err := types.ParseZTS(tc.input)
		c := TokenParseCase{
			Name:  tc.name,
			Input: tc.input,
			Valid: err == nil,
			Error: errStr(err),
		}
		if err == nil {
			c.RawBytesHex = toHex(z.Bytes())
			c.Normalized = z.String()
		}
		out.TokenParseCases = append(out.TokenParseCases, c)
	}

	// 4. HashHeights
	hhCases := []struct {
		name string
		hh   types.HashHeight
	}{
		{"zero", types.ZeroHashHeight},
		{"genesis_height_1", types.HashHeight{Hash: sampleHash, Height: 1}},
		{"mid_height", types.HashHeight{Hash: types.NewHash([]byte("momentum-42")), Height: 12345678}},
		{"max_uint64_height", types.HashHeight{Hash: types.NewHash([]byte("max")), Height: math.MaxUint64}},
	}
	for _, tc := range hhCases {
		hh := tc.hh
		ser := nom.SerializeHashHeightProto(hh)
		dec, err := nom.DeserializeHashHeightProto(ser)
		if err != nil || dec != hh {
			panic(fmt.Sprintf("HashHeight roundtrip failed: %v", err))
		}
		rawBytes := hh.Bytes()
		out.HashHeights = append(out.HashHeights, HashHeightVector{
			Name:        tc.name,
			HashHex:     hh.Hash.String(),
			Height:      hh.Height,
			IsZero:      hh.IsZero(),
			RawBytesHex: toHex(rawBytes[:]),
			ProtoHex:    toHex(ser),
			JSON:        mustJSONString(hh),
		})
	}

	// 5. AccountHeaders
	ahCases := []struct {
		name string
		ah   types.AccountHeader
	}{
		{"zero", types.AccountHeader{Address: types.ZeroAddress, HashHeight: types.ZeroHashHeight}},
		{"user_block", types.AccountHeader{Address: User1.Address, HashHeight: types.HashHeight{Hash: sampleHash, Height: 7}}},
		{"contract_block", types.AccountHeader{Address: types.PlasmaContract, HashHeight: types.HashHeight{Hash: types.NewHash([]byte("plasma-block")), Height: 100000}}},
		{"max_height", types.AccountHeader{Address: Pillar1.Address, HashHeight: types.HashHeight{Hash: types.NewHash([]byte("max-ah")), Height: math.MaxUint64}}},
	}
	for _, tc := range ahCases {
		ah := tc.ah
		ser := nom.SerializeAccountHeaderProto(ah)
		dec, err := nom.DeserializeAccountHeaderProto(ser)
		if err != nil || dec != ah {
			panic(fmt.Sprintf("AccountHeader roundtrip failed: %v", err))
		}
		rawBytes := ah.Bytes()
		out.AccountHeaders = append(out.AccountHeaders, AccountHeaderVector{
			Name:        tc.name,
			Address:     ah.Address.String(),
			HashHex:     ah.Hash.String(),
			Height:      ah.Height,
			RawBytesHex: toHex(rawBytes[:]),
			ProtoHex:    toHex(ser),
			JSON:        mustJSONString(ah),
		})
	}

	// 6. Sporks (ImplementedSpork constants + sporkInfo ABI storage & JSON)
	implSporks := []struct {
		name string
		id   types.SporkId
	}{
		{"AcceleratorSpork", types.AcceleratorSpork},
		{"HtlcSpork", types.HtlcSpork},
		{"PtlcSpork", types.PtlcSpork},
		{"BridgeAndLiquiditySpork", types.BridgeAndLiquiditySpork},
		{"Libp2pSpork", types.Libp2pSpork},
		{"DynamicPlasmaSpork", types.DynamicPlasmaSpork},
		{"EmbeddedRefundSpork", types.EmbeddedRefundSpork},
		{"EpochRewardTermsSpork", types.EpochRewardTermsSpork},
	}
	for _, sp := range implSporks {
		out.ImplementedSporks = append(out.ImplementedSporks, ImplementedSporkVector{
			Name:       sp.name,
			SporkIdHex: sp.id.String(),
		})
	}

	sporkEntries := []struct {
		name  string
		spork *spork.SporkInfo
	}{
		{
			"unactivated",
			&spork.SporkInfo{
				Id:                types.NewHash([]byte("spork-1")),
				Name:              "spork-alpha",
				Description:       "Initial test spork",
				Activated:         false,
				EnforcementHeight: 0,
			},
		},
		{
			"activated",
			&spork.SporkInfo{
				Id:                types.DynamicPlasmaSpork,
				Name:              "dynamic-plasma",
				Description:       "Enables dynamic plasma pricing and v2 momentums",
				Activated:         true,
				EnforcementHeight: 15000000,
			},
		},
		{
			"empty_description",
			&spork.SporkInfo{
				Id:                types.PtlcSpork,
				Name:              "spork-ptlc",
				Description:       "",
				Activated:         true,
				EnforcementHeight: 9,
			},
		},
	}
	for _, se := range sporkEntries {
		data := must(spork.ABI().PackVariable("sporkInfo", se.spork.Id, se.spork.Name, se.spork.Description,
			se.spork.Activated, se.spork.EnforcementHeight))
		parsed := &spork.SporkInfo{}
		mustNoErr(spork.ABI().UnpackVariable(parsed, "sporkInfo", data))
		key := spork.SporkInfoKey(se.spork.Id)
		if parsed.Id != se.spork.Id || parsed.Name != se.spork.Name || parsed.Description != se.spork.Description ||
			parsed.Activated != se.spork.Activated || parsed.EnforcementHeight != se.spork.EnforcementHeight {
			panic("Spork ABI roundtrip failed")
		}
		out.SporkEntries = append(out.SporkEntries, SporkEntryVector{
			Name:              se.name,
			IdHex:             se.spork.Id.String(),
			SporkName:         se.spork.Name,
			Description:       se.spork.Description,
			Activated:         se.spork.Activated,
			EnforcementHeight: se.spork.EnforcementHeight,
			StorageKeyHex:     toHex(key[:]),
			ABIDataHex:        toHex(data),
			JSON:              mustJSONString(sporkJSON{se.spork.Id.String(), se.spork.Name, se.spork.Description, se.spork.Activated, se.spork.EnforcementHeight}),
		})
	}

	// 7. PillarDelegations (protobuf wire bytes & JSON & sorting & merge/reduce)
	hugeWeight, _ := new(big.Int).SetString("1500000000000000000000000", 10)
	pdItems := []struct {
		name string
		pd   types.PillarDelegation
	}{
		{"zero_weight", types.PillarDelegation{Name: "Pillar-Zero", Producing: Pillar1.Address, Weight: common.ZeroUint256()}},
		{"small_weight", types.PillarDelegation{Name: Pillar1Name, Producing: Pillar1.Address, Weight: common.FromUint64(15000 * Zexp)}},
		{"huge_over_u64", types.PillarDelegation{Name: Pillar2Name, Producing: Pillar2.Address, Weight: bigToU256(hugeWeight)}},
	}
	for _, item := range pdItems {
		out.PillarDelegations = append(out.PillarDelegations, PillarDelegationVector{
			Name:        item.name,
			PillarName:  item.pd.Name,
			Producing:   item.pd.Producing.String(),
			WeightDec:   item.pd.Weight.String(),
			WeightBytes: weightBytesHex(item.pd.Weight),
			StringRepr:  fmt.Sprintf("%s@%s", item.pd.Name, item.pd.Weight),
			ProtoHex:    toHex(election.EncodePillarDelegationProto(item.pd)),
			JSON:        mustJSONString(pillarDelegationJSON{item.pd.Name, item.pd.Producing, json.Number(item.pd.Weight.String())}),
		})
	}

	// SortPDByWeight test (descending weight, tiebreak ascending name)
	unsorted := []types.PillarDelegation{
		{Name: "Beta", Producing: Pillar2.Address, Weight: common.FromUint64(500)},
		{Name: "Alpha", Producing: Pillar1.Address, Weight: common.FromUint64(500)},
		{Name: "Gamma", Producing: Pillar3.Address, Weight: common.FromUint64(1000)},
		{Name: "Delta", Producing: Pillar4.Address, Weight: common.FromUint64(0)},
	}
	sortItems := func(pds []types.PillarDelegation) []PillarSortItem {
		items := make([]PillarSortItem, len(pds))
		for i, pd := range pds {
			items[i] = PillarSortItem{Name: pd.Name, Producing: pd.Producing.String(), WeightDec: pd.Weight.String()}
		}
		return items
	}
	sorted := append([]types.PillarDelegation(nil), unsorted...)
	types.SortPDByWeight(sorted)
	sortOutput := sortItems(sorted)
	out.PillarSortCase = PillarSortVector{Input: sortItems(unsorted), Sorted: sortOutput}

	// Epoch averaging of per-tick weights: go-zenon-v1 has no Merge/Reduce helpers, it sums
	// and divides inside LegacyDposV1. The same truncating Uint256 arithmetic is used here.
	type weights struct {
		total   common.Uint256
		backers map[types.Address]common.Uint256
	}
	u := common.FromUint64
	ticks := []weights{
		{u(1000), map[types.Address]common.Uint256{User1.Address: u(700), User2.Address: u(300)}},
		{u(505), map[types.Address]common.Uint256{User2.Address: u(205), User3.Address: u(300)}},
	}
	addU := func(a, b common.Uint256) common.Uint256 {
		sum, overflow := a.Add(b)
		if overflow {
			panic("weight overflow")
		}
		return sum
	}
	merged := weights{backers: map[types.Address]common.Uint256{}}
	for _, tick := range ticks {
		merged.total = addU(merged.total, tick.total)
		for a, v := range tick.backers {
			merged.backers[a] = addU(merged.backers[a], v)
		}
	}
	divU := func(v common.Uint256) common.Uint256 {
		q, _, err := v.DivMod(u(3))
		mustNoErr(err)
		return q
	}
	reduced := weights{total: divU(merged.total), backers: map[types.Address]common.Uint256{}}
	for a, v := range merged.backers {
		reduced.backers[a] = divU(v)
	}
	collectBackers := func(m map[types.Address]common.Uint256) []BackerAmount {
		res := make([]BackerAmount, 0, len(m))
		for a, v := range m {
			res = append(res, BackerAmount{Address: a.String(), AmountDec: v.String()})
		}
		sort.Slice(res, func(i, j int) bool { return res[i].Address < res[j].Address })
		return res
	}
	out.PillarMergeReduce = PillarMergeReduceVector{
		Divisor:       3,
		MergedWeight:  merged.total.String(),
		MergedBackers: collectBackers(merged.backers),
		ReducedWeight: reduced.total.String(),
		ReducedBacker: collectBackers(reduced.backers),
	}

	// ElectionData protobuf roundtrip
	ed := &election.ElectionData{
		Producers:   []types.Address{Pillar1.Address, Pillar2.Address, Pillar3.Address, Pillar1.Address},
		Delegations: sorted,
	}
	edBytes := election.EncodeElectionDataProto(ed)
	if !bytes.Equal(edBytes, election.EncodeElectionDataProto(must(election.DecodeElectionDataProto(edBytes)))) {
		panic("ElectionData protobuf roundtrip mismatch")
	}
	edProducers := make([]string, len(ed.Producers))
	for i, p := range ed.Producers {
		edProducers[i] = p.String()
	}
	out.ElectionDataCases = append(out.ElectionDataCases, ElectionDataVector{
		Name:        "basic_3_pillars_4_slots",
		Producers:   edProducers,
		Delegations: sortOutput,
		ProtoHex:    toHex(edBytes),
	})

	// ConsensusPointProto wire vector
	point := &points.ConsensusPoint{
		PrevHash:    types.NewHash([]byte("prev-epoch")),
		EndHash:     types.NewHash([]byte("end-epoch")),
		TotalWeight: bigToU256(hugeWeight),
		Content: map[string]*points.ProducerDetail{
			Pillar1Name: {Name: Pillar1Name, FactualNum: 120, ExpectedNum: 120, Weight: common.FromUint64(15000 * Zexp)},
			Pillar2Name: {Name: Pillar2Name, FactualNum: 118, ExpectedNum: 120},
		},
	}
	out.ConsensusPoints = append(out.ConsensusPoints, ConsensusPointVector{
		Name:        "epoch_point",
		PrevHashHex: point.PrevHash.String(),
		EndHashHex:  point.EndHash.String(),
		TotalWeight: hugeWeight.String(),
		Content: []ProducerDetailItem{
			{Name: Pillar1Name, FactualNum: 120, ExpectedNum: 120, WeightDec: big.NewInt(15000 * Zexp).String()},
			{Name: Pillar2Name, FactualNum: 118, ExpectedNum: 120, WeightDec: "0"},
		},
		ProtoHex: toHex(points.EncodeConsensusPointProto(point)),
	})

	// 8. common.Uint256 32-byte encoding. nil encodes as zero; a value above 2^256-1 has no
	// Uint256 form, so its encoded and decoded fields stay empty.
	two256 := new(big.Int).Lsh(big.NewInt(1), 256)
	bigCases := []struct {
		name string
		val  *big.Int
	}{
		{"nil", nil},
		{"zero", big.NewInt(0)},
		{"one", big.NewInt(1)},
		{"255", big.NewInt(255)},
		{"256", big.NewInt(256)},
		{"max_u64", new(big.Int).SetUint64(math.MaxUint64)},
		{"big_p255m1", bigP255m1()},
		{"max_u256", new(big.Int).Sub(two256, big.NewInt(1))},
		{"2_pow_256_untruncated_33_bytes", two256},
	}
	for _, bc := range bigCases {
		v := CommonBigIntBytesVector{Name: bc.name, IsNil: bc.val == nil, ValueDec: "nil"}
		if bc.val != nil {
			v.ValueDec = bc.val.String()
		}
		if u, outOfRange := common.FromBigIntWrap(bc.val); !outOfRange {
			enc := u.ToBytes32()
			v.EncodedHex = toHex(enc[:])
			v.DecodedDec = must(common.FromBytes(enc[:])).String()
		}
		out.CommonBigIntBytes = append(out.CommonBigIntBytes, v)
	}

	// Verify json roundtrip on Hash, Address, ZTS, HashHeight, AccountHeader
	var tmpAddr types.Address
	if err := json.Unmarshal([]byte(out.EmbeddedAddresses[0].JSON), &tmpAddr); err != nil || tmpAddr != types.PlasmaContract {
		panic("Address JSON roundtrip failed")
	}

	// 9. M4 Crypto Parity Oracle Vectors (secp256k1, BIP-340, Ed25519, PTLC, Base64, Bech32 pad=true)
	populateCryptoParityVectors(out)

	return out
}

func populateCryptoParityVectors(out *CryptoTypesVectors) {
	out.Secp256k1RecoverCases = []Secp256k1RecoverVector{}
	out.Secp256k1DecompressCases = []Secp256k1DecompressVector{}
	out.Bip340SchnorrCases = []Bip340SchnorrVector{}
	out.Ed25519VerifyCases = []Ed25519VerifyVector{}
	out.Ed25519PointLockCases = []Ed25519PointLockVector{}
	out.Secp256k1PointScalarCases = []Secp256k1PointScalarVector{}
	out.Base64StdCases = []Base64StdVector{}
	out.Bech32PadCases = []Bech32PadVector{}

	secpN := new(big.Int).SetBytes(mustHex("fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141"))
	secpP := new(big.Int).SetBytes(mustHex("fffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2f"))
	secpPMinusN := new(big.Int).Sub(secpP, secpN)

	// --- 9a. crypto.RecoverPubkey ---
	addRecover := func(name string, msg, sig []byte) []byte {
		rec, err := crypto.RecoverPubkey(msg, sig)
		v := Secp256k1RecoverVector{
			Name:   name,
			MsgHex: toHex(msg),
			SigHex: toHex(sig),
		}
		if err != nil {
			v.Valid = false
			v.Error = errStr(err)
		} else {
			v.Valid = true
			v.RecoveredPubKey65Hex = toHex(rec[:])
		}
		out.Secp256k1RecoverCases = append(out.Secp256k1RecoverCases, v)
		return rec[:]
	}

	msgRecArr := crypto.Keccak256([]byte("zenon-bridge-recover-parity"))
	msgRec := msgRecArr[:]
	var sigV0, sigV1, pubV0, pubV1 []byte
	for i := uint32(1); i <= 100 && (sigV0 == nil || sigV1 == nil); i++ {
		var seed [32]byte
		binary.BigEndian.PutUint32(seed[28:], i)
		sigArr := must(crypto.SignRecoverable(msgRec, seed[:]))
		pubArr := must(crypto.ScalarBaseMult(seed))
		sig, pub65 := sigArr[:], pubArr[:]
		if sig[64] == 0 && sigV0 == nil {
			sigV0 = sig
			pubV0 = pub65
		} else if sig[64] == 1 && sigV1 == nil {
			sigV1 = sig
			pubV1 = pub65
		}
	}
	if sigV0 == nil || sigV1 == nil {
		panic("failed to find both v=0 and v=1 secp256k1 signatures")
	}

	if rec := addRecover("low_s_v0_valid", msgRec, sigV0); !bytes.Equal(rec, pubV0) {
		panic("v0 recovered pubkey mismatch")
	}
	if rec := addRecover("low_s_v1_valid", msgRec, sigV1); !bytes.Equal(rec, pubV1) {
		panic("v1 recovered pubkey mismatch")
	}

	// Flip low-S to high-S: s' = N - s, v' = v ^ 1 -> recovers EXACT same pubkey!
	flipHighS := func(sig []byte, flipV bool) []byte {
		cp := append([]byte{}, sig...)
		sVal := new(big.Int).SetBytes(cp[32:64])
		highS := new(big.Int).Sub(secpN, sVal)
		copy(cp[32:64], leftPad32(highS.Bytes()))
		if flipV {
			cp[64] ^= 1
		}
		return cp
	}
	highSV0 := flipHighS(sigV0, true)
	if rec := addRecover("high_s_v0_flipped_v1_valid", msgRec, highSV0); !bytes.Equal(rec, pubV0) {
		panic("high-S flipped v0 recovered pubkey mismatch")
	}
	highSV1 := flipHighS(sigV1, true)
	if rec := addRecover("high_s_v1_flipped_v0_valid", msgRec, highSV1); !bytes.Equal(rec, pubV1) {
		panic("high-S flipped v1 recovered pubkey mismatch")
	}
	// Same high-S without flipping V recovers a different valid key (proves parity bit effect)
	addRecover("high_s_unflipped_v_different_key", msgRec, flipHighS(sigV0, false))

	// recid 2 and 3 (x = r + n < p): scan small r >= 1 with fixed low-S s until valid on curve
	fixedS := leftPad32(big.NewInt(0x123456789abcdef).Bytes())
	var sigRec2, sigRec3, pubRec2 []byte
	for rVal := uint64(1); rVal <= 1000; rVal++ {
		sig2 := make([]byte, 65)
		binary.BigEndian.PutUint64(sig2[24:32], rVal)
		copy(sig2[32:64], fixedS)
		sig2[64] = 2
		rec2, err2 := crypto.RecoverPubkey(msgRec, sig2)
		if err2 == nil {
			sig3 := append([]byte{}, sig2...)
			sig3[64] = 3
			if _, err3 := crypto.RecoverPubkey(msgRec, sig3); err3 == nil {
				sigRec2 = sig2
				sigRec3 = sig3
				pubRec2 = rec2[:]
				break
			}
		}
	}
	if sigRec2 == nil {
		panic("failed to find valid recid=2/3 secp256k1 signature")
	}
	addRecover("recid_2_valid", msgRec, sigRec2)
	addRecover("recid_3_valid", msgRec, sigRec3)
	if rec := addRecover("recid_2_high_s_flipped_to_3_valid", msgRec, flipHighS(sigRec2, true)); !bytes.Equal(rec, pubRec2) {
		panic("recid=2 high-S flipped recovered pubkey mismatch")
	}

	// recid 2/3 with r >= p - n (so x = r + n >= p -> invalid)
	sigRec2Overflow := make([]byte, 65)
	copy(sigRec2Overflow[0:32], leftPad32(secpPMinusN.Bytes()))
	copy(sigRec2Overflow[32:64], fixedS)
	sigRec2Overflow[64] = 2
	addRecover("recid_2_r_eq_p_minus_n_invalid", msgRec, sigRec2Overflow)
	sigRec3Overflow := append([]byte{}, sigRec2Overflow...)
	sigRec3Overflow[64] = 3
	addRecover("recid_3_r_eq_p_minus_n_invalid", msgRec, sigRec3Overflow)

	// Invalid r, s, v, lengths
	makeSigRS := func(r, s *big.Int, v byte) []byte {
		sig := make([]byte, 65)
		copy(sig[0:32], leftPad32(r.Bytes()))
		copy(sig[32:64], leftPad32(s.Bytes()))
		sig[64] = v
		return sig
	}
	addRecover("invalid_r_zero", msgRec, makeSigRS(big.NewInt(0), big.NewInt(1), 0))
	addRecover("invalid_r_equals_n", msgRec, makeSigRS(secpN, big.NewInt(1), 0))
	addRecover("invalid_r_gt_n", msgRec, makeSigRS(new(big.Int).Add(secpN, big.NewInt(1)), big.NewInt(1), 0))
	addRecover("invalid_r_all_ff", msgRec, append(append(bytes.Repeat([]byte{0xff}, 32), leftPad32(big.NewInt(1).Bytes())...), 0))
	addRecover("invalid_s_zero", msgRec, makeSigRS(big.NewInt(1), big.NewInt(0), 0))
	addRecover("invalid_s_equals_n", msgRec, makeSigRS(big.NewInt(1), secpN, 0))
	sigV4 := append([]byte{}, sigV0...)
	sigV4[64] = 4
	addRecover("invalid_v_4", msgRec, sigV4)
	sigV27 := append([]byte{}, sigV0...)
	sigV27[64] = 27
	addRecover("invalid_v_27", msgRec, sigV27)
	sigV255 := append([]byte{}, sigV0...)
	sigV255[64] = 255
	addRecover("invalid_v_255", msgRec, sigV255)
	addRecover("invalid_sig_len_64", msgRec, sigV0[:64])
	addRecover("invalid_sig_len_66", msgRec, append(append([]byte{}, sigV0...), 0))
	addRecover("invalid_msg_len_31", msgRec[:31], sigV0)
	addRecover("invalid_msg_len_33", append(append([]byte{}, msgRec...), 0), sigV0)

	// --- 9b. crypto.DecompressPubkey and its pre-DynamicPlasma minimal-coordinate form ---
	addDecompress := func(name string, compressed []byte) {
		v := Secp256k1DecompressVector{
			Name:          name,
			CompressedHex: toHex(compressed),
		}
		if padded, err := crypto.DecompressPubkey(compressed); err == nil {
			v.Valid = true
			v.UncompressedPaddedHex = toHex(padded[:])
			v.UncompressedUnpaddedHex = toHex(must(crypto.DecompressPubkeyLegacyMinimal(compressed)))
			v.XLen, v.YLen = coordLens(padded)
		}
		out.Secp256k1DecompressCases = append(out.Secp256k1DecompressCases, v)
	}

	deriveCoordShape := func(shortX, shortY bool, wantPrefix byte) []byte {
		var seed [32]byte
		for i := uint32(1); i <= 100000; i++ {
			binary.BigEndian.PutUint32(seed[28:], i)
			pub65 := must(crypto.ScalarBaseMult(seed))
			comp := must(crypto.CompressPubkey(pub65[:]))
			if wantPrefix != 0 && comp[0] != wantPrefix {
				continue
			}
			xLen, yLen := coordLens(pub65)
			if (xLen < 32) == shortX && (yLen < 32) == shortY {
				return comp[:]
			}
		}
		panic(fmt.Sprintf("failed to derive compressed key (shortX=%v shortY=%v prefix=%x)", shortX, shortY, wantPrefix))
	}

	validEven := deriveCoordShape(false, false, 0x02)
	validOdd := deriveCoordShape(false, false, 0x03)
	shortXComp := deriveCoordShape(true, false, 0)
	shortYComp := deriveCoordShape(false, true, 0)

	// Find a valid on-curve compressed point where BOTH X and Y have leading zero bytes
	var shortBothComp []byte
	for xVal := uint64(1); xVal <= 5000 && shortBothComp == nil; xVal++ {
		for _, prefix := range []byte{0x02, 0x03} {
			cand := make([]byte, 33)
			cand[0] = prefix
			binary.BigEndian.PutUint64(cand[25:33], xVal)
			pub65, err := crypto.DecompressPubkey(cand)
			if err != nil {
				continue
			}
			if xLen, yLen := coordLens(pub65); xLen < 32 && yLen < 32 {
				shortBothComp = cand
				break
			}
		}
	}
	if shortBothComp == nil {
		panic("failed to find valid secp256k1 point with both short X and short Y")
	}

	// Find smallest off-curve x
	var offCurveComp []byte
	for x := byte(1); x != 0; x++ {
		cand := make([]byte, 33)
		cand[0], cand[32] = 0x02, x
		if _, err := crypto.DecompressPubkey(cand); err != nil {
			offCurveComp = cand
			break
		}
	}
	if offCurveComp == nil {
		panic("failed to find off-curve x")
	}

	addDecompress("valid_prefix_02_full_coords", validEven)
	addDecompress("valid_prefix_03_full_coords", validOdd)
	addDecompress("valid_leading_zero_x", shortXComp)
	addDecompress("valid_leading_zero_y", shortYComp)
	addDecompress("valid_leading_zero_x_and_y", shortBothComp)
	addDecompress("invalid_off_curve_small_x", offCurveComp)
	addDecompress("invalid_x_zero", append([]byte{0x02}, make([]byte, 32)...))
	addDecompress("invalid_x_equals_p", append([]byte{0x02}, leftPad32(secpP.Bytes())...))
	addDecompress("invalid_x_all_ff", append([]byte{0x02}, bytes.Repeat([]byte{0xff}, 32)...))
	addDecompress("invalid_all_zero_33", make([]byte, 33))
	addDecompress("invalid_prefix_04_33b", append([]byte{0x04}, validEven[1:]...))
	addDecompress("invalid_prefix_06_hybrid", append([]byte{0x06}, validEven[1:]...))
	addDecompress("invalid_len_32_x_only", validEven[1:])
	addDecompress("invalid_len_34", append(append([]byte{}, validEven...), 0x00))
	uncomp65 := must(crypto.DecompressPubkey(validEven))
	addDecompress("invalid_len_65_uncompressed", uncomp65[:])

	// --- 9c. BIP-340 Schnorr as the PTLC contract applies it ---
	addBip340 := func(name string, msg, pubKey, sig []byte) {
		_, _, pkErr := crypto.LiftX(pubKey)
		// VerifyWitness checks the signature encoding before the point lock, so an empty
		// lock separates "signature parses" (lock error) from "signature malformed".
		probe := ptlc.VerifyWitness(ptlc.PointTypeBIP340, nil, [32]byte{}, sig)
		out.Bip340SchnorrCases = append(out.Bip340SchnorrCases, Bip340SchnorrVector{
			Name:          name,
			MsgHex:        toHex(msg),
			PubKeyHex:     toHex(pubKey),
			SigHex:        toHex(sig),
			PubKeyValid:   pkErr == nil,
			SigParseValid: errors.Is(probe, vmerr.ErrInvalidPointLock),
			VerifyValid:   crypto.VerifyBIP340(pubKey, msg, sig),
		})
	}

	bPriv := bytes.Repeat([]byte{7}, 32)
	bPubArr := must(crypto.BIP340Pubkey(bPriv))
	bPubOtherArr := must(crypto.BIP340Pubkey(bytes.Repeat([]byte{9}, 32)))
	bPub32, bPubOther32 := bPubArr[:], bPubOtherArr[:]
	bMsgArr := ptlc.UnlockMessageHash(100, ptlc.PointTypeBIP340, types.NewHash([]byte("bip340-oracle")), User1.Address)
	bMsg := bMsgArr[:]
	signAux := func(aux byte) []byte {
		sig := must(crypto.SignBIP340(bPriv, bMsg, append([]byte{aux}, make([]byte, 31)...)))
		return sig[:]
	}
	bSig1, bSig2 := signAux(1), signAux(2)

	bWrongMsg := append([]byte{}, bMsg...)
	bWrongMsg[0] ^= 0x01
	bTamperedR := append([]byte{}, bSig1...)
	bTamperedR[0] ^= 0x01
	bTamperedS := append([]byte{}, bSig1...)
	bTamperedS[63] ^= 0x01
	bSigSGeN := append(append([]byte{}, bSig1[:32]...), leftPad32(secpN.Bytes())...)
	bSigRGeP := append(leftPad32(secpP.Bytes()), bSig1[32:]...)

	addBip340("valid_aux_1", bMsg, bPub32, bSig1)
	addBip340("valid_aux_2_alternate_nonce", bMsg, bPub32, bSig2)
	addBip340("invalid_wrong_msg", bWrongMsg, bPub32, bSig1)
	addBip340("invalid_wrong_pubkey", bMsg, bPubOther32, bSig1)
	addBip340("invalid_tampered_r", bMsg, bPub32, bTamperedR)
	addBip340("invalid_tampered_s", bMsg, bPub32, bTamperedS)
	addBip340("invalid_sig_s_equals_n", bMsg, bPub32, bSigSGeN)
	addBip340("invalid_sig_r_equals_p", bMsg, bPub32, bSigRGeP)
	addBip340("invalid_sig_len_0", bMsg, bPub32, []byte{})
	addBip340("invalid_sig_len_16", bMsg, bPub32, bytes.Repeat([]byte{0xab}, 16))
	addBip340("invalid_sig_len_31", bMsg, bPub32, bytes.Repeat([]byte{0xab}, 31))
	addBip340("invalid_sig_len_63", bMsg, bPub32, bSig1[:63])
	addBip340("invalid_sig_len_65", bMsg, bPub32, append(append([]byte{}, bSig1...), 0x00))
	addBip340("invalid_pubkey_len_31", bMsg, bPub32[:31], bSig1)
	addBip340("invalid_pubkey_len_33", bMsg, validEven, bSig1)
	addBip340("invalid_pubkey_off_curve", bMsg, offCurveComp[1:], bSig1)
	addBip340("invalid_pubkey_x_ge_p", bMsg, bytes.Repeat([]byte{0xff}, 32), bSig1)
	addBip340("invalid_msg_len_31", bMsg[:31], bPub32, bSig1)
	addBip340("invalid_msg_len_33", append(append([]byte{}, bMsg...), 0x00), bPub32, bSig1)

	// --- 9d. Ed25519 Verify (crypto.VerifyEd25519, RFC 8032 cofactorless) ---
	addEd25519 := func(name string, pub, msg, sig []byte) {
		out.Ed25519VerifyCases = append(out.Ed25519VerifyCases, Ed25519VerifyVector{
			Name:      name,
			PubKeyHex: toHex(pub),
			MsgHex:    toHex(msg),
			SigHex:    toHex(sig),
			Valid:     crypto.VerifyEd25519(pub, msg, sig),
		})
	}

	edMsg := []byte("zenon-ed25519-verify-parity")
	edSigValid := mustSign(User1, edMsg)
	edSigEmpty := mustSign(User1, []byte{})
	edWrongMsg := append([]byte{}, edMsg...)
	edWrongMsg[0] ^= 0x01
	edTamperedSig := append([]byte{}, edSigValid...)
	edTamperedSig[0] ^= 0x01

	ed25519L := []byte{
		0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
		0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
	}
	edSigSPlusL := append([]byte{}, edSigValid...)
	carry := 0
	for i := 0; i < 32; i++ {
		sum := int(edSigSPlusL[32+i]) + int(ed25519L[i]) + carry
		edSigSPlusL[32+i] = byte(sum)
		carry = sum >> 8
	}
	if carry != 0 {
		panic("s + L overflowed 32 bytes")
	}

	identityBytes := mustHex("0100000000000000000000000000000000000000000000000000000000000000")
	identitySignBit := mustHex("0100000000000000000000000000000000000000000000000000000000000080")
	identityYEqPPlus1 := mustHex("eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f")
	order4YEqP := mustHex("edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f")
	forgedIdentitySig := append(append([]byte{}, identityBytes...), make([]byte, 32)...)
	identitySEqLSig := append(append([]byte{}, identityBytes...), ed25519L...)

	// Prime-order key A = [a]B with a = SHA-512("zenon-non-canonical-R-scalar") mod L, and two
	// signatures over edMsg whose R is a non-canonical encoding of the identity (r = 0, so
	// S = SHA-512(R || A || M) * a mod L). go-zenon-v1 exports no Edwards scalar arithmetic,
	// so these inputs are fixed bytes.
	aPubBytes := mustHex("7612a9a48668b2603eb9d63efc96e9d0a2795dda97761b68e31e97733d109a73")
	sigNonCanonRYEqPPlus1 := mustHex("eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f99ce5982fcbf29bf6cf3434e6134f7398631b17f241b8b43220f5ef925cceb05")
	sigNonCanonRSignBit := mustHex("0100000000000000000000000000000000000000000000000000000000000080b91500631805fd4e45c2c1602c0fc17efba5ec58b67c3d170e4c35747a498700")

	// Find a message where k mod 4 == 0 for non-canonical order-4 A = (y = p) with R=identity, S=0
	var order4Msg []byte
	for i := 0; i < 200; i++ {
		candMsg := []byte(fmt.Sprintf("zenon-order4-noncanon-%d", i))
		if crypto.VerifyEd25519(order4YEqP, candMsg, forgedIdentitySig) {
			order4Msg = candMsg
			break
		}
	}
	if order4Msg == nil {
		panic("failed to find message with k mod 4 == 0 for order-4 A")
	}

	addEd25519("valid_standard", User1.Public, edMsg, edSigValid)
	addEd25519("valid_empty_msg", User1.Public, []byte{}, edSigEmpty)
	addEd25519("invalid_tampered_msg", User1.Public, edWrongMsg, edSigValid)
	addEd25519("invalid_tampered_sig", User1.Public, edMsg, edTamperedSig)
	addEd25519("invalid_wrong_pubkey", User2.Public, edMsg, edSigValid)
	addEd25519("invalid_s_ge_l_shifted", User1.Public, edMsg, edSigSPlusL)
	addEd25519("invalid_s_equals_l_identity", identityBytes, edMsg, identitySEqLSig)
	addEd25519("valid_identity_pubkey_forged_sig", identityBytes, edMsg, forgedIdentitySig)
	addEd25519("non_canonical_A_identity_y_eq_p_plus_1", identityYEqPPlus1, edMsg, forgedIdentitySig)
	addEd25519("non_canonical_A_identity_sign_bit", identitySignBit, edMsg, forgedIdentitySig)
	addEd25519("non_canonical_A_order4_y_eq_p", order4YEqP, order4Msg, forgedIdentitySig)
	addEd25519("non_canonical_R_y_eq_p_plus_1_prime_key", aPubBytes, edMsg, sigNonCanonRYEqPPlus1)
	addEd25519("non_canonical_R_sign_bit_prime_key", aPubBytes, edMsg, sigNonCanonRSignBit)
	addEd25519("invalid_pubkey_len_31", User1.Public[:31], edMsg, edSigValid)
	addEd25519("invalid_sig_len_63", User1.Public, edMsg, edSigValid[:63])
	addEd25519("invalid_sig_len_65", User1.Public, edMsg, append(append([]byte{}, edSigValid...), 0x00))

	// --- 9e. Ed25519 PTLC point locks (crypto.ValidateEd25519PointLock) ---
	addEdPointLock := func(name string, pointLock []byte) {
		pt, err := crypto.DecompressEd25519Point(pointLock)
		setBytesOK := err == nil
		isSmallOrder := setBytesOK && pt.IsSmallOrder()
		out.Ed25519PointLockCases = append(out.Ed25519PointLockCases, Ed25519PointLockVector{
			Name:          name,
			PointLockHex:  toHex(pointLock),
			SetBytesValid: setBytesOK,
			IsSmallOrder:  isSmallOrder,
			Valid:         crypto.ValidateEd25519PointLock(pointLock) == nil,
		})
	}

	smallOrderLocks := []struct {
		name string
		hex  string
	}{
		{"small_order_identity", "0100000000000000000000000000000000000000000000000000000000000000"},
		{"small_order_order_2", "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"},
		{"small_order_order_4", "0000000000000000000000000000000000000000000000000000000000000000"},
		{"small_order_order_4_negated", "0000000000000000000000000000000000000000000000000000000000000080"},
		{"small_order_order_8_first", "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05"},
		{"small_order_order_8_first_negated", "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc85"},
		{"small_order_order_8_second", "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a"},
		{"small_order_order_8_second_negated", "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa"},
		{"small_order_identity_sign_bit", "0100000000000000000000000000000000000000000000000000000000000080"},
		{"small_order_order_2_sign_bit", "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"},
		{"small_order_order_4_y_eq_p", "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"},
		{"small_order_order_4_y_eq_p_negated", "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"},
		{"small_order_identity_y_eq_p_plus_1", "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"},
		{"small_order_identity_y_eq_p_plus_1_negated", "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"},
	}
	for _, sl := range smallOrderLocks {
		addEdPointLock(sl.name, mustHex(sl.hex))
	}
	addEdPointLock("invalid_undecodable_off_curve", bytes.Repeat([]byte{0x02}, 32))
	addEdPointLock("invalid_len_0", []byte{})
	addEdPointLock("invalid_len_31", User1.Public[:31])
	addEdPointLock("invalid_len_33", append(append([]byte{}, User1.Public...), 0x00))
	addEdPointLock("valid_user1_pubkey", User1.Public)
	addEdPointLock("valid_pillar1_pubkey", Pillar1.Public)

	// Torsion-mixed point: User1's key plus the order-8 point above, so 8*(P+T) = 8*P != 0 and
	// the lock is valid. Fixed bytes: go-zenon-v1 exports no point addition.
	addEdPointLock("valid_torsion_mixed_prime_plus_order8", mustHex("fea0bb765bbb22e25dd40f1909ebf3f3eaf86b498e55c67a424682ce252ba62b"))

	// --- 9f. secp256k1 adaptor-point scalars (ptlc.VerifyWitness, PointTypeSecp256k1Point) ---
	addPointScalar := func(name string, pointLock, scalar []byte) {
		out.Secp256k1PointScalarCases = append(out.Secp256k1PointScalarCases, Secp256k1PointScalarVector{
			Name:         name,
			PointLockHex: toHex(pointLock),
			ScalarHex:    toHex(scalar),
			Valid:        ptlc.VerifyWitness(ptlc.PointTypeSecp256k1Point, pointLock, [32]byte{}, scalar) == nil,
		})
	}
	scalar32 := func(v *big.Int) []byte { return leftPad32(v.Bytes()) }
	psSecret := scalar32(big.NewInt(123456789))
	psOther := scalar32(big.NewInt(123456788))
	psNeg := scalar32(new(big.Int).Sub(secpN, big.NewInt(123456789)))
	psPoint65 := must(crypto.ScalarBaseMult([32]byte(psSecret)))
	psLockArr := must(crypto.CompressPubkey(psPoint65[:]))
	psLock := psLockArr[:]

	secpOrderBytes := leftPad32(secpN.Bytes())
	psPlusOrder := new(big.Int).Add(new(big.Int).SetBytes(psSecret), secpN)
	psLockOtherPrefix := append([]byte{}, psLock...)
	psLockOtherPrefix[0] ^= 1

	addPointScalar("valid_scalar", psLock, psSecret)
	addPointScalar("invalid_different_scalar", psLock, psOther)
	addPointScalar("invalid_negated_scalar", psLock, psNeg)
	addPointScalar("invalid_zero_scalar", psLock, make([]byte, 32))
	addPointScalar("invalid_group_order", psLock, secpOrderBytes)
	addPointScalar("invalid_scalar_plus_order", psLock, leftPad32(psPlusOrder.Bytes()))
	addPointScalar("invalid_all_ff_scalar", psLock, bytes.Repeat([]byte{0xff}, 32))
	addPointScalar("invalid_scalar_len_0", psLock, []byte{})
	addPointScalar("invalid_scalar_len_31", psLock, psSecret[1:])
	addPointScalar("invalid_scalar_len_33", psLock, append([]byte{0}, psSecret...))
	addPointScalar("invalid_scalar_len_64", psLock, bytes.Repeat([]byte{1}, 64))
	addPointScalar("invalid_point_other_prefix", psLockOtherPrefix, psSecret)
	addPointScalar("invalid_point_len_32", psLock[1:], psSecret)
	addPointScalar("invalid_point_len_65", psPoint65[:], psSecret)

	// --- 9g. Base64 (encoding/base64.StdEncoding) ---
	addB64 := func(name, input string) {
		dec, err := base64.StdEncoding.DecodeString(input)
		v := Base64StdVector{
			Name:  name,
			Input: input,
		}
		if err != nil {
			v.Valid = false
			v.Error = errStr(err)
		} else {
			v.Valid = true
			v.DecodedHex = toHex(dec)
			v.Reencoded = base64.StdEncoding.EncodeToString(dec)
		}
		out.Base64StdCases = append(out.Base64StdCases, v)
	}

	// Real 65-byte secp256k1 signature (65 % 3 == 2 -> 88 chars ending in "=") with trailing 2 pad bits flipped
	sig65CanonB64 := base64.StdEncoding.EncodeToString(sigV0)
	if len(sig65CanonB64) != 88 || sig65CanonB64[87] != '=' || sig65CanonB64[86] == '=' {
		panic(fmt.Sprintf("unexpected 65-byte sig base64 format: %q", sig65CanonB64))
	}
	const b64Alpha = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
	idx86 := bytes.IndexByte([]byte(b64Alpha), sig65CanonB64[86])
	if idx86 < 0 {
		panic("invalid b64 char at index 86")
	}
	// Low 2 bits of char 86 are unused padding bits for a 65-byte payload (65 % 3 == 2).
	sig65NonZeroPadBytes := []byte(sig65CanonB64)
	sig65NonZeroPadBytes[86] = b64Alpha[idx86^0x03]
	sig65NonZeroPadB64 := string(sig65NonZeroPadBytes)
	decSigNonZero, err := base64.StdEncoding.DecodeString(sig65NonZeroPadB64)
	if err != nil || !bytes.Equal(decSigNonZero, sigV0) {
		panic("65-byte sig non-zero pad bit failed Go StdEncoding roundtrip")
	}
	sig65WithNewline := sig65CanonB64[:44] + "\n" + sig65CanonB64[44:]

	// Also real 64-byte signature (64 % 3 == 1 -> 88 chars ending in "==") with trailing 4 pad bits flipped
	sig64CanonB64 := base64.StdEncoding.EncodeToString(edSigValid)
	if len(sig64CanonB64) != 88 || sig64CanonB64[86:] != "==" {
		panic(fmt.Sprintf("unexpected 64-byte sig base64 format: %q", sig64CanonB64))
	}
	idx85 := bytes.IndexByte([]byte(b64Alpha), sig64CanonB64[85])
	if idx85 < 0 {
		panic("invalid b64 char at index 85")
	}
	sig64NonZeroPadBytes := []byte(sig64CanonB64)
	sig64NonZeroPadBytes[85] = b64Alpha[idx85^0x0f]
	sig64NonZeroPadB64 := string(sig64NonZeroPadBytes)
	decSig64NonZero, err := base64.StdEncoding.DecodeString(sig64NonZeroPadB64)
	if err != nil || !bytes.Equal(decSig64NonZero, edSigValid) {
		panic("64-byte sig non-zero pad bit failed Go StdEncoding roundtrip")
	}

	addB64("valid_empty", "")
	addB64("valid_canonical_1b", "QQ==")
	addB64("valid_canonical_2b", "QUI=")
	addB64("valid_canonical_3b", "QUJD")
	addB64("valid_sig65_canonical", sig65CanonB64)
	addB64("valid_nonzero_pad_2bits_QUJ", "QUJ=")
	addB64("valid_nonzero_pad_4bits_QR", "QR==")
	addB64("valid_nonzero_pad_4bits_Qf", "Qf==")
	addB64("valid_sig65_nonzero_trailing_pad_bits", sig65NonZeroPadB64)
	addB64("valid_sig64_nonzero_trailing_pad_bits", sig64NonZeroPadB64)
	addB64("valid_newline_mid_payload", "QU\nI=")
	addB64("valid_newline_before_pad", "QUI\n=")
	addB64("valid_newline_after_pad", "QUI=\n")
	addB64("valid_newline_leading", "\nQUI=")
	addB64("valid_crlf_mid_payload", "QU\r\nI=")
	addB64("valid_mixed_cr_lf_and_nonzero_pad", "\r\nQ\r\nU\nJ\r=\n")
	addB64("valid_sig65_with_embedded_lf", sig65WithNewline)
	addB64("invalid_missing_pad_1", "QUI")
	addB64("invalid_missing_pad_2", "QQ")
	addB64("invalid_single_char", "Q")
	addB64("invalid_extra_pad_QUI_eq_eq", "QUI==")
	addB64("invalid_extra_pad_QU_eq_eq_eq", "QU===")
	addB64("invalid_extra_pad_Q_eq_eq_eq", "Q===")
	addB64("invalid_all_pad_4", "====")
	addB64("invalid_single_pad", "=")
	addB64("invalid_alphabet_bang", "QU!I")
	addB64("invalid_url_safe_underscore", "QU_I")
	addB64("invalid_url_safe_dash", "QU-I")
	addB64("invalid_embedded_space", "QU I=")
	addB64("invalid_embedded_tab", "QUI\t=")
	addB64("invalid_garbage_after_pad_1", "QUI=A")
	addB64("invalid_garbage_after_pad_4", "QUI=AAAA")
	addB64("invalid_garbage_after_double_pad", "QQ==A")
	addB64("invalid_garbage_after_pad_and_newline", "QUI=\nA")
	addB64("invalid_space_after_pad", "QUI= ")

	// --- 9h. Bech32 pad=true cases (types.ParseAddress / types.ParseZTS) ---
	addBech32Addr := func(name string, symCount int, input string) {
		addr, err := types.ParseAddress(input)
		v := Bech32PadVector{
			Name:        name,
			Kind:        "address",
			SymbolCount: symCount,
			Input:       input,
		}
		if err != nil {
			v.Valid = false
			v.Error = errStr(err)
		} else {
			v.Valid = true
			v.RawBytesHex = toHex(addr.Bytes())
			v.Normalized = addr.String()
		}
		out.Bech32PadCases = append(out.Bech32PadCases, v)
	}
	addBech32ZTS := func(name string, symCount int, input string) {
		zts, err := types.ParseZTS(input)
		v := Bech32PadVector{
			Name:        name,
			Kind:        "zts",
			SymbolCount: symCount,
			Input:       input,
		}
		if err != nil {
			v.Valid = false
			v.Error = errStr(err)
		} else {
			v.Valid = true
			v.RawBytesHex = toHex(zts.Bytes())
			v.Normalized = zts.String()
		}
		out.Bech32PadCases = append(out.Bech32PadCases, v)
	}

	mustBech32Encode := func(hrp string, fiveBits []byte) string {
		s, err := crypto.EncodeBech32(hrp, fiveBits)
		if err != nil {
			panic(err)
		}
		return s
	}
	mustBech32EncodeM := func(hrp string, fiveBits []byte) string {
		s, err := crypto.EncodeBech32m(hrp, fiveBits)
		if err != nil {
			panic(err)
		}
		return s
	}

	// 31-symbol address: 31*5 = 155 bits -> ConvertBits(5, 8, true) pads 5 zero bits -> 20 bytes!
	syms31NonZero := make([]byte, 31)
	for i := range syms31NonZero {
		syms31NonZero[i] = byte((i + 1) % 32)
	}
	syms31NonZero[0] = 0 // user class byte = 0
	syms31NonZero[30] = 0x1f
	syms31Zero := make([]byte, 31)
	syms30 := syms31NonZero[:30]
	syms33 := append(append([]byte{}, syms31NonZero...), 0x05, 0x0a)
	user1FiveBits, err := crypto.ConvertBits(User1.Address.Bytes(), 8, 5, true)
	if err != nil {
		panic(err)
	}

	addBech32Addr("address_31_symbols_nonzero_tail_pad_true", 31, mustBech32Encode("z", syms31NonZero))
	addBech32Addr("address_31_symbols_all_zero_pad_true", 31, mustBech32Encode("z", syms31Zero))
	addBech32Addr("address_32_symbols_standard", 32, User1.Address.String())
	addBech32Addr("address_30_symbols_too_short", 30, mustBech32Encode("z", syms30))
	addBech32Addr("address_33_symbols_too_long", 33, mustBech32Encode("z", syms33))
	// types.ParseAddress accepts Bech32m on decode while encoding always uses BIP-173 Bech32.
	addBech32Addr("address_32_symbols_bech32m_go_accepts", 32, mustBech32EncodeM("z", user1FiveBits))
	badAddr := []byte(User1.Address.String())
	badAddr[len(badAddr)-1] = 'q'
	if string(badAddr) == User1.Address.String() {
		badAddr[len(badAddr)-1] = 'p'
	}
	addBech32Addr("address_32_symbols_bad_checksum", 32, string(badAddr))

	// 15-symbol ZTS: 15*5 = 75 bits -> ConvertBits(5, 8, true) pads 5 zero bits -> 10 bytes!
	syms15NonZero := make([]byte, 15)
	for i := range syms15NonZero {
		syms15NonZero[i] = byte((i*3 + 1) % 32)
	}
	syms15NonZero[14] = 0x1f
	syms15Zero := make([]byte, 15)
	syms14 := syms15NonZero[:14]
	syms17 := append(append([]byte{}, syms15NonZero...), 0x03, 0x07)
	znnFiveBits, err := crypto.ConvertBits(types.ZnnTokenStandard.Bytes(), 8, 5, true)
	if err != nil {
		panic(err)
	}

	addBech32ZTS("zts_15_symbols_nonzero_tail_pad_true", 15, mustBech32Encode("zts", syms15NonZero))
	addBech32ZTS("zts_15_symbols_all_zero_pad_true", 15, mustBech32Encode("zts", syms15Zero))
	addBech32ZTS("zts_16_symbols_standard", 16, types.ZnnTokenStandard.String())
	addBech32ZTS("zts_14_symbols_too_short", 14, mustBech32Encode("zts", syms14))
	addBech32ZTS("zts_17_symbols_too_long", 17, mustBech32Encode("zts", syms17))
	addBech32ZTS("zts_16_symbols_bech32m_go_accepts", 16, mustBech32EncodeM("zts", znnFiveBits))
	badZts := []byte(types.ZnnTokenStandard.String())
	badZts[len(badZts)-1] = 'q'
	addBech32ZTS("zts_16_symbols_bad_checksum", 16, string(badZts))
}

// coordLens returns the minimal big-endian byte lengths of X and Y of an uncompressed key.
func coordLens(pub65 [65]byte) (xLen, yLen int) {
	return len(bytes.TrimLeft(pub65[1:33], "\x00")), len(bytes.TrimLeft(pub65[33:], "\x00"))
}
