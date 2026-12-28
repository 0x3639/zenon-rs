package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"strings"

	"github.com/0x3639/go-zenon-v1/internal/codec/proto"
	"github.com/0x3639/go-zenon-v1/internal/codec/rlp"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/verifier"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

// dynamicPlasmaMomentumVersion is the momentum version that hashes the next prices.
const dynamicPlasmaMomentumVersion = 2

type NomVectors struct {
	Meta                 VectorMeta                 `json:"meta"`
	MaxAmountDigits      int                        `json:"max_amount_digits"`
	MaxDescendantDepth   int                        `json:"max_descendant_depth"`
	AccountBlocks        []AccountBlockVector       `json:"account_blocks"`
	AccountBlockJSONEdge []AccountBlockJSONEdgeCase `json:"account_block_json_edge_cases"`
	JSONDecodeCases      []JSONDecodeCase           `json:"json_decode_cases"`
	AmountDecodeCases    []AmountDecodeCase         `json:"amount_decode_cases"`
	MomentumContentSort  MomentumContentSortVector  `json:"momentum_content_sort"`
	Momentums            []MomentumVector           `json:"momentums"`
	DetailedMomentums    []DetailedMomentumVector   `json:"detailed_momentums"`
}

type HashHeightField struct {
	Hash   string `json:"hash"`
	Height uint64 `json:"height"`
}

type AccountHeaderField struct {
	Address string `json:"address"`
	Hash    string `json:"hash"`
	Height  uint64 `json:"height"`
}

type AccountBlockFields struct {
	Version              uint64          `json:"version"`
	ChainIdentifier      uint64          `json:"chain_identifier"`
	BlockType            uint64          `json:"block_type"`
	Hash                 string          `json:"hash"`
	PreviousHash         string          `json:"previous_hash"`
	Height               uint64          `json:"height"`
	MomentumAcknowledged HashHeightField `json:"momentum_acknowledged"`
	Address              string          `json:"address"`
	ToAddress            string          `json:"to_address"`
	AmountDec            string          `json:"amount_dec"`
	// AmountWasNil is always false: common.Uint256 has no nil state.
	AmountWasNil     bool                 `json:"amount_was_nil"`
	TokenStandard    string               `json:"token_standard"`
	FromBlockHash    string               `json:"from_block_hash"`
	DescendantBlocks []AccountBlockFields `json:"descendant_blocks"`
	DataHex          string               `json:"data_hex"`
	FusedPlasma      uint64               `json:"fused_plasma"`
	Difficulty       uint64               `json:"difficulty"`
	NonceHex         string               `json:"nonce_hex"`
	BasePlasma       uint64               `json:"base_plasma"`
	TotalPlasma      uint64               `json:"total_plasma"`
	ChangesHash      string               `json:"changes_hash"`
	PublicKeyHex     string               `json:"public_key_hex"`
	SignatureHex     string               `json:"signature_hex"`
}

type AccountBlockVector struct {
	Name                   string             `json:"name"`
	Fields                 AccountBlockFields `json:"fields"`
	DescendantBlocksHash   string             `json:"descendant_blocks_hash_hex"`
	ComputedHash           string             `json:"computed_hash_hex"`
	HashMatches            bool               `json:"hash_matches"`
	IsSendBlock            bool               `json:"is_send_block"`
	IsReceiveBlock         bool               `json:"is_receive_block"`
	SignatureValid         bool               `json:"signature_valid"`
	ProducerAddress        string             `json:"producer_address"`
	ProducerMatchesAddress bool               `json:"producer_matches_address"`
	ProtoHex               string             `json:"proto_hex"`
	JSON                   string             `json:"json"`
}

type AccountBlockJSONEdgeCase struct {
	Name          string  `json:"name"`
	InputJSON     string  `json:"input_json"`
	Valid         bool    `json:"valid"`
	DecodedAmount string  `json:"decoded_amount_dec,omitempty"`
	Error         *string `json:"error,omitempty"`
}

// AmountDecodeCase is a serialized account block whose amount is at or past the 256-bit limit.
type AmountDecodeCase struct {
	Name     string  `json:"name"`
	Codec    string  `json:"codec"` // "proto" or "rlp"
	InputHex string  `json:"input_hex"`
	Valid    bool    `json:"valid"`
	Error    *string `json:"error,omitempty"`
}

type MomentumContentSortVector struct {
	InputHeaders   []AccountHeaderField `json:"input_headers"`
	SortedHeaders  []AccountHeaderField `json:"sorted_headers"`
	ContentBytes   string               `json:"content_bytes_hex"`
	ContentHashHex string               `json:"content_hash_hex"`
}

type MomentumFields struct {
	Version         uint64               `json:"version"`
	ChainIdentifier uint64               `json:"chain_identifier"`
	Hash            string               `json:"hash"`
	PreviousHash    string               `json:"previous_hash"`
	Height          uint64               `json:"height"`
	TimestampUnix   uint64               `json:"timestamp_unix"`
	DataHex         string               `json:"data_hex"`
	Content         []AccountHeaderField `json:"content"`
	ChangesHash     string               `json:"changes_hash"`
	PublicKeyHex    string               `json:"public_key_hex"`
	SignatureHex    string               `json:"signature_hex"`
	NextFusionPrice uint64               `json:"next_fusion_price"`
	NextWorkPrice   uint64               `json:"next_work_price"`
}

type MomentumVector struct {
	Name              string         `json:"name"`
	Fields            MomentumFields `json:"fields"`
	ContentBytesHex   string         `json:"content_bytes_hex"`
	ContentHashHex    string         `json:"content_hash_hex"`
	ComputedHashHex   string         `json:"computed_hash_hex"`
	HashMatches       bool           `json:"hash_matches"`
	SignatureValid    bool           `json:"signature_valid"`
	StaticVerifyError *string        `json:"static_verify_error,omitempty"`
	ProtoHex          string         `json:"proto_hex"`
	JSON              string         `json:"json"`
}

type DetailedMomentumVector struct {
	Name             string   `json:"name"`
	MomentumHash     string   `json:"momentum_hash"`
	MomentumProtoHex string   `json:"momentum_proto_hex"`
	BlockHashes      []string `json:"block_hashes"`
	JSON             string   `json:"json"`
}

func extractAccountBlockFields(ab *nom.AccountBlock) AccountBlockFields {
	desc := make([]AccountBlockFields, len(ab.DescendantBlocks))
	for i, d := range ab.DescendantBlocks {
		desc[i] = extractAccountBlockFields(d)
	}
	return AccountBlockFields{
		Version:         ab.Version,
		ChainIdentifier: ab.ChainIdentifier,
		BlockType:       ab.BlockType,
		Hash:            ab.Hash.String(),
		PreviousHash:    ab.PreviousHash.String(),
		Height:          ab.Height,
		MomentumAcknowledged: HashHeightField{
			Hash:   ab.MomentumAcknowledged.Hash.String(),
			Height: ab.MomentumAcknowledged.Height,
		},
		Address:          ab.Address.String(),
		ToAddress:        ab.ToAddress.String(),
		AmountDec:        ab.Amount.String(),
		TokenStandard:    ab.TokenStandard.String(),
		FromBlockHash:    ab.FromBlockHash.String(),
		DescendantBlocks: desc,
		DataHex:          toHex(ab.Data),
		FusedPlasma:      ab.FusedPlasma,
		Difficulty:       ab.Difficulty,
		NonceHex:         toHex(ab.Nonce.Data[:]),
		BasePlasma:       ab.BasePlasma,
		TotalPlasma:      ab.TotalPlasma,
		ChangesHash:      ab.ChangesHash.String(),
		PublicKeyHex:     toHex(ab.PublicKey),
		SignatureHex:     toHex(ab.Signature),
	}
}

// descendantBlocksHash is the descendant digest inside the account-block hash preimage
// (AccountBlock.ComputeHash computes it inline and exports no accessor).
func descendantBlocksHash(ab *nom.AccountBlock) types.Hash {
	var joined []byte
	for _, d := range ab.DescendantBlocks {
		joined = append(joined, d.Hash[:]...)
	}
	return types.NewHash(joined)
}

func makeAccountBlockVector(name string, ab *nom.AccountBlock) AccountBlockVector {
	protoBytes, err := ab.SerializeProto()
	if err != nil {
		panic(fmt.Sprintf("AccountBlock.Serialize(%s): %v", name, err))
	}
	dec, err := nom.DeserializeAccountBlockProto(protoBytes)
	if err != nil {
		panic(fmt.Sprintf("DeserializeAccountBlock(%s): %v", name, err))
	}
	if !ab.EqualBytes(dec) {
		panic(fmt.Sprintf("AccountBlock protobuf roundtrip bytes mismatch on %s", name))
	}

	sigValid := crypto.VerifyEd25519(ab.PublicKey, ab.Hash[:], ab.Signature)
	computed := ab.ComputeHash()
	producer := types.PubKeyToAddress(ab.PublicKey)

	return AccountBlockVector{
		Name:                   name,
		Fields:                 extractAccountBlockFields(ab),
		DescendantBlocksHash:   descendantBlocksHash(ab).String(),
		ComputedHash:           computed.String(),
		HashMatches:            computed == ab.Hash,
		IsSendBlock:            ab.IsSendBlock(),
		IsReceiveBlock:         ab.IsReceiveBlock(),
		SignatureValid:         sigValid,
		ProducerAddress:        producer.String(),
		ProducerMatchesAddress: producer == ab.Address,
		ProtoHex:               toHex(protoBytes),
		JSON:                   mustJSONString(ab),
	}
}

func makeMomentumVector(name string, m *nom.Momentum) MomentumVector {
	protoBytes, err := m.SerializeProto()
	if err != nil {
		panic(fmt.Sprintf("Momentum.Serialize(%s): %v", name, err))
	}
	dec, err := nom.DeserializeMomentumProto(protoBytes)
	if err != nil {
		panic(fmt.Sprintf("DeserializeMomentum(%s): %v", name, err))
	}
	protoBytes2, err := dec.SerializeProto()
	if err != nil || !bytes.Equal(protoBytes, protoBytes2) {
		panic(fmt.Sprintf("Momentum protobuf roundtrip mismatch on %s", name))
	}

	contentFields := make([]AccountHeaderField, len(m.Content))
	for i, h := range m.Content {
		contentFields[i] = AccountHeaderField{
			Address: h.Address.String(),
			Hash:    h.Hash.String(),
			Height:  h.Height,
		}
	}
	computed := m.ComputeHash()
	sigValid := crypto.VerifyEd25519(m.PublicKey, m.Hash[:], m.Signature)
	staticErr := verifier.VerifyMomentumStatic(m)

	return MomentumVector{
		Name: name,
		Fields: MomentumFields{
			Version:         m.Version,
			ChainIdentifier: m.ChainIdentifier,
			Hash:            m.Hash.String(),
			PreviousHash:    m.PreviousHash.String(),
			Height:          m.Height,
			TimestampUnix:   m.TimestampUnix,
			DataHex:         toHex(m.Data),
			Content:         contentFields,
			ChangesHash:     m.ChangesHash.String(),
			PublicKeyHex:    toHex(m.PublicKey),
			SignatureHex:    toHex(m.Signature),
			NextFusionPrice: m.NextFusionPrice,
			NextWorkPrice:   m.NextWorkPrice,
		},
		ContentBytesHex:   toHex(m.Content.Bytes()),
		ContentHashHex:    contentHash(m.Content),
		ComputedHashHex:   computed.String(),
		HashMatches:       computed == m.Hash,
		SignatureValid:    sigValid,
		StaticVerifyError: errStr(staticErr),
		ProtoHex:          toHex(protoBytes),
		JSON:              mustJSONString(m),
	}
}

func signBlock(ab *nom.AccountBlock, kp *wallet.KeyPair) {
	ab.Hash = ab.ComputeHash()
	ab.PublicKey = append([]byte(nil), kp.Public...)
	ab.Signature = mustSign(kp, ab.Hash[:])
}

func signMomentum(m *nom.Momentum, kp *wallet.KeyPair) {
	m.Hash = m.ComputeHash()
	m.PublicKey = append([]byte(nil), kp.Public...)
	m.Signature = mustSign(kp, m.Hash[:])
}

func generateNom() *NomVectors {
	out := &NomVectors{
		Meta:               makeMeta("nom"),
		MaxAmountDigits:    common.MaxAmountDigits,
		MaxDescendantDepth: nom.MaxDescendantDepth,
	}

	ma := types.HashHeight{
		Hash:   types.NewHash([]byte("ack-momentum-10")),
		Height: 10,
	}

	// 1. Empty default (zero value, "nil" amount in the case name is historical)
	emptyNil := &nom.AccountBlock{}
	emptyNil.Hash = emptyNil.ComputeHash()
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("empty_amount_nil", emptyNil))

	// 2. Empty with Amount = 0
	emptyZero := &nom.AccountBlock{Amount: common.FromUint64(0)}
	emptyZero.Hash = emptyZero.ComputeHash()
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("empty_amount_zero", emptyZero))

	// 3. Genesis receive
	genesisRecv := &nom.AccountBlock{
		Version:         1,
		ChainIdentifier: 1,
		BlockType:       nom.BlockTypeGenesisReceive,
		Height:          1,
		Address:         User1.Address,
		Amount:          common.FromUint64(0),
		ChangesHash:     types.NewHash([]byte("genesis-changes-user1")),
	}
	genesisRecv.Hash = genesisRecv.ComputeHash()
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("genesis_receive", genesisRecv))

	// 4. User send basic
	userSend := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         genesisRecv.Hash,
		Height:               2,
		MomentumAcknowledged: ma,
		Address:              User1.Address,
		ToAddress:            User2.Address,
		Amount:               common.FromUint64(250 * Zexp),
		TokenStandard:        types.ZnnTokenStandard,
		FusedPlasma:          pow.AccountBlockBasePlasma,
		BasePlasma:           pow.AccountBlockBasePlasma,
		TotalPlasma:          pow.AccountBlockBasePlasma,
		ChangesHash:          types.NewHash([]byte("user1-send-changes")),
	}
	signBlock(userSend, User1)
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("user_send_basic", userSend))

	// 5. User send with data, PoW nonce, and max amount (2^255 - 1)
	userSendPoW := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         userSend.Hash,
		Height:               3,
		MomentumAcknowledged: ma,
		Address:              User1.Address,
		ToAddress:            User3.Address,
		Amount:               bigToU256(bigP255m1()),
		TokenStandard:        types.QsrTokenStandard,
		Data:                 []byte("zenon-memo-payload-0123456789"),
		FusedPlasma:          10500,
		Difficulty:           15750000,
		Nonce:                nom.Nonce{Data: [8]byte{0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef}},
		BasePlasma:           21000 + 29*68,
		TotalPlasma:          21000,
		ChangesHash:          types.NewHash([]byte("user1-pow-send-changes")),
	}
	signBlock(userSendPoW, User1)
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("user_send_with_data_and_pow", userSendPoW))

	// 6. User receive
	userRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserReceive,
		PreviousHash:         types.ZeroHash,
		Height:               1,
		MomentumAcknowledged: ma,
		Address:              User2.Address,
		Amount:               common.FromUint64(0),
		FromBlockHash:        userSend.Hash,
		FusedPlasma:          pow.AccountBlockBasePlasma,
		BasePlasma:           pow.AccountBlockBasePlasma,
		TotalPlasma:          pow.AccountBlockBasePlasma,
		ChangesHash:          types.NewHash([]byte("user2-recv-changes")),
	}
	signBlock(userRecv, User2)
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("user_receive", userRecv))

	// 7. Contract call (Plasma.Fuse)
	fuseCallData := must(plasma.ABI().PackMethod("Fuse", User2.Address))
	contractCall := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         userSendPoW.Hash,
		Height:               4,
		MomentumAcknowledged: ma,
		Address:              User1.Address,
		ToAddress:            types.PlasmaContract,
		Amount:               common.FromUint64(100 * Zexp),
		TokenStandard:        types.QsrTokenStandard,
		Data:                 fuseCallData,
		FusedPlasma:          pow.EmbeddedSimplePlasma,
		BasePlasma:           pow.EmbeddedSimplePlasma,
		TotalPlasma:          pow.EmbeddedSimplePlasma,
		ChangesHash:          types.NewHash([]byte("plasma-fuse-call-changes")),
	}
	signBlock(contractCall, User1)
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("contract_call_plasma_fuse", contractCall))

	// 8. Contract receive with 2 ContractSend descendant blocks
	contractPrev := types.NewHash([]byte("sentinel-prev-1"))
	desc1 := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeContractSend,
		PreviousHash:         contractPrev,
		Height:               2,
		MomentumAcknowledged: ma,
		Address:              types.SentinelContract,
		ToAddress:            User1.Address,
		Amount:               common.FromUint64(5000 * Zexp),
		TokenStandard:        types.ZnnTokenStandard,
	}
	desc1.Hash = desc1.ComputeHash()

	desc2 := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeContractSend,
		PreviousHash:         desc1.Hash,
		Height:               3,
		MomentumAcknowledged: ma,
		Address:              types.SentinelContract,
		ToAddress:            User1.Address,
		Amount:               common.FromUint64(50000 * Zexp),
		TokenStandard:        types.QsrTokenStandard,
	}
	desc2.Hash = desc2.ComputeHash()

	contractRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeContractReceive,
		PreviousHash:         desc2.Hash,
		Height:               4,
		MomentumAcknowledged: ma,
		Address:              types.SentinelContract,
		Amount:               common.FromUint64(0),
		FromBlockHash:        types.NewHash([]byte("sentinel-revoke-send")),
		Data:                 binary.BigEndian.AppendUint64(nil, 1), // resultSuccess
		DescendantBlocks:     []*nom.AccountBlock{desc1, desc2},
		ChangesHash:          types.NewHash([]byte("sentinel-revoke-changes")),
	}
	contractRecv.Hash = contractRecv.ComputeHash()
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("contract_receive_with_descendants", contractRecv))

	// 9. Invalid signature (1 bit flipped)
	badSigBlock := userSend.Copy()
	badSigBlock.Signature[0] ^= 0x80
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("invalid_signature_bitflip", badSigBlock))

	// 10. Valid signature from User2 on block claiming Address = User1 (Producer != Address)
	wrongProducer := userSend.Copy()
	wrongProducer.PublicKey = append([]byte(nil), User2.Public...)
	wrongProducer.Signature = mustSign(User2, wrongProducer.Hash[:])
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("valid_sig_wrong_producer_address", wrongProducer))

	// AccountBlock JSON decoding edge cases
	validSendJSON := mustJSONString(userSend)
	replaceField := func(src, key string, val interface{}) string {
		var m map[string]interface{}
		if err := json.Unmarshal([]byte(src), &m); err != nil {
			panic(err)
		}
		m[key] = val
		b, err := json.Marshal(m)
		if err != nil {
			panic(err)
		}
		return string(b)
	}
	jsonEdgeCases := []struct {
		name  string
		input string
	}{
		{"valid_roundtrip", validSendJSON},
		// Historical case name: go-zenon-v1 rejects a non-numeric amount.
		{"non_numeric_amount_silently_zero", replaceField(validSendJSON, "amount", "not-a-number")},
		{"amount_exceeds_max_digits", replaceField(validSendJSON, "amount", strings.Repeat("9", common.MaxAmountDigits+1))},
		{"bad_nonce_length", replaceField(validSendJSON, "nonce", "001122")},
		{"null_descendant_rejected", replaceField(validSendJSON, "descendantBlocks", []interface{}{nil})},
		{"empty_amount", replaceField(validSendJSON, "amount", "")},
		{"null_amount", replaceField(validSendJSON, "amount", nil)},
		{"sign_only_amount", replaceField(validSendJSON, "amount", "+")},
		{"plus_signed_amount", replaceField(validSendJSON, "amount", "+42")},
		{"negative_amount", replaceField(validSendJSON, "amount", "-42")},
		{"negative_zero_amount", replaceField(validSendJSON, "amount", "-0")},
		{"negative_77_digit_amount", replaceField(validSendJSON, "amount", "-"+strings.Repeat("9", common.MaxAmountDigits))},
		{"plus_and_77_digit_amount", replaceField(validSendJSON, "amount", "+"+strings.Repeat("9", common.MaxAmountDigits))},
	}
	for _, jc := range jsonEdgeCases {
		var decoded nom.AccountBlock
		err := json.Unmarshal([]byte(jc.input), &decoded)
		c := AccountBlockJSONEdgeCase{
			Name:      jc.name,
			InputJSON: jc.input,
			Valid:     err == nil,
			Error:     errStr(err),
		}
		if err == nil {
			c.DecodedAmount = decoded.Amount.String()
		}
		out.AccountBlockJSONEdge = append(out.AccountBlockJSONEdge, c)
	}

	out.JSONDecodeCases = jsonDecodeCases()
	out.AmountDecodeCases = amountDecodeCases(userSend)

	// MomentumContent sorting vector
	unsortedBlocks := []*nom.AccountBlock{contractRecv, userRecv, userSend, contractCall}
	inHeaders := make([]AccountHeaderField, len(unsortedBlocks))
	for i, b := range unsortedBlocks {
		h := b.Header()
		inHeaders[i] = AccountHeaderField{Address: h.Address.String(), Hash: h.Hash.String(), Height: h.Height}
	}
	sortedContent := nom.NewMomentumContent(unsortedBlocks)
	outHeaders := make([]AccountHeaderField, len(sortedContent))
	for i, h := range sortedContent {
		outHeaders[i] = AccountHeaderField{Address: h.Address.String(), Hash: h.Hash.String(), Height: h.Height}
	}
	out.MomentumContentSort = MomentumContentSortVector{
		InputHeaders:   inHeaders,
		SortedHeaders:  outHeaders,
		ContentBytes:   toHex(sortedContent.Bytes()),
		ContentHashHex: contentHash(sortedContent),
	}

	// Momentums
	mV1Empty := &nom.Momentum{
		Version:         1,
		ChainIdentifier: 1,
		PreviousHash:    types.ZeroHash,
		Height:          1,
		TimestampUnix:   1637755200,
		Data:            []byte("genesis-extra"),
		Content:         nom.MomentumContent{},
		ChangesHash:     types.NewHash([]byte("m1-changes")),
	}
	mV1Empty.Hash = mV1Empty.ComputeHash()
	out.Momentums = append(out.Momentums, makeMomentumVector("v1_empty_unsigned", mV1Empty))

	mV1Content := &nom.Momentum{
		Version:         1,
		ChainIdentifier: 1,
		PreviousHash:    mV1Empty.Hash,
		Height:          2,
		TimestampUnix:   1637755210,
		Data:            []byte{},
		Content:         sortedContent,
		ChangesHash:     types.NewHash([]byte("m2-changes")),
	}
	signMomentum(mV1Content, Pillar1)
	out.Momentums = append(out.Momentums, makeMomentumVector("v1_with_content_signed", mV1Content))

	// v1 with non-zero NextFusionPrice / NextWorkPrice -> Verify ComputeHash does NOT include them when Version == 1!
	mV1WithPrices := &nom.Momentum{
		Version:         1,
		ChainIdentifier: 1,
		PreviousHash:    mV1Empty.Hash,
		Height:          2,
		TimestampUnix:   1637755210,
		Data:            []byte{},
		Content:         sortedContent,
		ChangesHash:     types.NewHash([]byte("m2-changes")),
		NextFusionPrice: 9999,
		NextWorkPrice:   8888,
	}
	signMomentum(mV1WithPrices, Pillar1)
	if mV1WithPrices.Hash != mV1Content.Hash {
		panic("v1 momentum ComputeHash should ignore NextFusionPrice/NextWorkPrice")
	}
	out.Momentums = append(out.Momentums, makeMomentumVector("v1_prices_ignored_in_hash", mV1WithPrices))

	// v2 Dynamic Plasma floor prices
	mV2Floor := &nom.Momentum{
		Version:         dynamicPlasmaMomentumVersion,
		ChainIdentifier: 1,
		PreviousHash:    mV1Content.Hash,
		Height:          3,
		TimestampUnix:   1637755220,
		Data:            []byte{},
		Content:         nom.NewMomentumContent([]*nom.AccountBlock{userSend, userRecv}),
		ChangesHash:     types.NewHash([]byte("m3-v2-changes")),
		NextFusionPrice: 1000,
		NextWorkPrice:   1000,
	}
	signMomentum(mV2Floor, Pillar2)
	out.Momentums = append(out.Momentums, makeMomentumVector("v2_dynamic_plasma_floor", mV2Floor))

	// v2 Dynamic Plasma elevated prices
	mV2Elevated := &nom.Momentum{
		Version:         dynamicPlasmaMomentumVersion,
		ChainIdentifier: 1,
		PreviousHash:    mV2Floor.Hash,
		Height:          4,
		TimestampUnix:   1637755230,
		Data:            []byte("v2-data"),
		Content:         sortedContent,
		ChangesHash:     types.NewHash([]byte("m4-v2-changes")),
		NextFusionPrice: 15250,
		NextWorkPrice:   3400,
	}
	signMomentum(mV2Elevated, Pillar3)
	out.Momentums = append(out.Momentums, makeMomentumVector("v2_dynamic_plasma_elevated", mV2Elevated))

	// v2 invalid signature
	mV2BadSig := &nom.Momentum{
		Version:         mV2Elevated.Version,
		ChainIdentifier: mV2Elevated.ChainIdentifier,
		Hash:            mV2Elevated.Hash,
		PreviousHash:    mV2Elevated.PreviousHash,
		Height:          mV2Elevated.Height,
		TimestampUnix:   mV2Elevated.TimestampUnix,
		Data:            mV2Elevated.Data,
		Content:         mV2Elevated.Content,
		ChangesHash:     mV2Elevated.ChangesHash,
		PublicKey:       append([]byte(nil), mV2Elevated.PublicKey...),
		Signature:       append([]byte(nil), mV2Elevated.Signature...),
		NextFusionPrice: mV2Elevated.NextFusionPrice,
		NextWorkPrice:   mV2Elevated.NextWorkPrice,
	}
	mV2BadSig.Signature[63] ^= 0x01
	out.Momentums = append(out.Momentums, makeMomentumVector("v2_invalid_signature", mV2BadSig))

	// DetailedMomentums
	dm1 := &nom.DetailedMomentum{
		Momentum:      mV1Content,
		AccountBlocks: []*nom.AccountBlock{userSend, userRecv, contractCall, contractRecv},
	}
	dm1Proto, _ := dm1.Momentum.SerializeProto()
	out.DetailedMomentums = append(out.DetailedMomentums, DetailedMomentumVector{
		Name:             "v1_detailed_momentum",
		MomentumHash:     dm1.Momentum.Hash.String(),
		MomentumProtoHex: toHex(dm1Proto),
		BlockHashes:      []string{userSend.Hash.String(), userRecv.Hash.String(), contractCall.Hash.String(), contractRecv.Hash.String()},
		JSON:             mustJSONString(dm1),
	})

	dm2 := &nom.DetailedMomentum{
		Momentum:      mV2Floor,
		AccountBlocks: []*nom.AccountBlock{userSend, userRecv},
	}
	dm2Proto, _ := dm2.Momentum.SerializeProto()
	out.DetailedMomentums = append(out.DetailedMomentums, DetailedMomentumVector{
		Name:             "v2_detailed_momentum",
		MomentumHash:     dm2.Momentum.Hash.String(),
		MomentumProtoHex: toHex(dm2Proto),
		BlockHashes:      []string{userSend.Hash.String(), userRecv.Hash.String()},
		JSON:             mustJSONString(dm2),
	})

	return out
}

func amountDecodeCases(block *nom.AccountBlock) []AmountDecodeCase {
	max := bytes.Repeat([]byte{0xff}, 32)
	twoPow256 := append([]byte{1}, make([]byte, 32)...)
	var out []AmountDecodeCase

	protoBlock := must(block.SerializeProto())
	for _, c := range []struct {
		name   string
		amount []byte
	}{
		{"proto_32_bytes_max", max},
		{"proto_33_bytes", twoPow256},
		{"proto_33_bytes_with_leading_zero", append([]byte{0}, max...)},
	} {
		// The last occurrence of a protobuf field wins, so this replaces the amount.
		input := proto.AppendTagBytes(append([]byte(nil), protoBlock...), 10, c.amount)
		_, err := nom.DeserializeAccountBlockProto(input)
		out = append(out, AmountDecodeCase{c.name, "proto", toHex(input), err == nil, errStr(err)})
	}

	wide := block.Copy()
	wide.Amount = common.MaxUint256()
	fields, _, err := rlp.SplitList(must(wide.EncodeRLP()))
	if err != nil {
		panic(err)
	}
	for _, c := range []struct {
		name   string
		amount []byte
	}{
		{"rlp_32_bytes_max", max},
		{"rlp_33_bytes", twoPow256},
		{"rlp_leading_zero", append([]byte{0}, max[1:]...)},
	} {
		old := rlp.AppendBytes(nil, max)
		if bytes.Count(fields, old) != 1 {
			panic("the maximal amount must occur once")
		}
		input := rlp.AppendList(nil, bytes.Replace(fields, old, rlp.AppendBytes(nil, c.amount), 1))
		_, err := nom.DecodeAccountBlockRLP(input)
		out = append(out, AmountDecodeCase{c.name, "rlp", toHex(input), err == nil, errStr(err)})
	}
	return out
}
