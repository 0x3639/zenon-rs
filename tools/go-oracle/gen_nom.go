package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"math/big"
	"strings"

	g "github.com/zenon-network/go-zenon/chain/genesis/mock"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/common"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/verifier"
	"github.com/zenon-network/go-zenon/vm/constants"
	"github.com/zenon-network/go-zenon/vm/embedded/definition"
	"github.com/zenon-network/go-zenon/wallet"
)

type NomVectors struct {
	Meta                 VectorMeta                  `json:"meta"`
	MaxAmountDigits      int                         `json:"max_amount_digits"`
	MaxDescendantDepth   int                         `json:"max_descendant_depth"`
	AccountBlocks        []AccountBlockVector        `json:"account_blocks"`
	AccountBlockJSONEdge []AccountBlockJSONEdgeCase  `json:"account_block_json_edge_cases"`
	MomentumContentSort  MomentumContentSortVector   `json:"momentum_content_sort"`
	Momentums            []MomentumVector            `json:"momentums"`
	DetailedMomentums    []DetailedMomentumVector    `json:"detailed_momentums"`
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
	Version              uint64               `json:"version"`
	ChainIdentifier      uint64               `json:"chain_identifier"`
	BlockType            uint64               `json:"block_type"`
	Hash                 string               `json:"hash"`
	PreviousHash         string               `json:"previous_hash"`
	Height               uint64               `json:"height"`
	MomentumAcknowledged HashHeightField      `json:"momentum_acknowledged"`
	Address              string               `json:"address"`
	ToAddress            string               `json:"to_address"`
	AmountDec            string               `json:"amount_dec"`
	AmountWasNil         bool                 `json:"amount_was_nil"`
	TokenStandard        string               `json:"token_standard"`
	FromBlockHash        string               `json:"from_block_hash"`
	DescendantBlocks     []AccountBlockFields `json:"descendant_blocks"`
	DataHex              string               `json:"data_hex"`
	FusedPlasma          uint64               `json:"fused_plasma"`
	Difficulty           uint64               `json:"difficulty"`
	NonceHex             string               `json:"nonce_hex"`
	BasePlasma           uint64               `json:"base_plasma"`
	TotalPlasma          uint64               `json:"total_plasma"`
	ChangesHash          string               `json:"changes_hash"`
	PublicKeyHex         string               `json:"public_key_hex"`
	SignatureHex         string               `json:"signature_hex"`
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
	SignatureError         *string            `json:"signature_error,omitempty"`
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
	SignatureError    *string        `json:"signature_error,omitempty"`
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
	amtDec := "0"
	wasNil := ab.Amount == nil
	if ab.Amount != nil {
		amtDec = ab.Amount.String()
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
		AmountDec:        amtDec,
		AmountWasNil:     wasNil,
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

func makeAccountBlockVector(name string, ab *nom.AccountBlock) AccountBlockVector {
	protoBytes, err := ab.Serialize()
	if err != nil {
		panic(fmt.Sprintf("AccountBlock.Serialize(%s): %v", name, err))
	}
	dec, err := nom.DeserializeAccountBlock(protoBytes)
	if err != nil {
		panic(fmt.Sprintf("DeserializeAccountBlock(%s): %v", name, err))
	}
	if !ab.EqualBytes(dec) {
		panic(fmt.Sprintf("AccountBlock protobuf roundtrip bytes mismatch on %s", name))
	}

	sigValid, sigErr := wallet.VerifySignature(ab.PublicKey, ab.Hash.Bytes(), ab.Signature)
	computed := ab.ComputeHash()
	producer := types.PubKeyToAddress(ab.PublicKey)

	return AccountBlockVector{
		Name:                   name,
		Fields:                 extractAccountBlockFields(ab),
		DescendantBlocksHash:   ab.DescendantBlocksHash().String(),
		ComputedHash:           computed.String(),
		HashMatches:            computed == ab.Hash,
		IsSendBlock:            ab.IsSendBlock(),
		IsReceiveBlock:         ab.IsReceiveBlock(),
		SignatureValid:         sigValid,
		SignatureError:         errStr(sigErr),
		ProducerAddress:        producer.String(),
		ProducerMatchesAddress: producer == ab.Address,
		ProtoHex:               toHex(protoBytes),
		JSON:                   mustJSONString(ab),
	}
}

func makeMomentumVector(name string, m *nom.Momentum) MomentumVector {
	protoBytes, err := m.Serialize()
	if err != nil {
		panic(fmt.Sprintf("Momentum.Serialize(%s): %v", name, err))
	}
	dec, err := nom.DeserializeMomentum(protoBytes)
	if err != nil {
		panic(fmt.Sprintf("DeserializeMomentum(%s): %v", name, err))
	}
	protoBytes2, err := dec.Serialize()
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
	sigValid, sigErr := wallet.VerifySignature(m.PublicKey, m.Hash.Bytes(), m.Signature)
	staticErr := verifier.MomentumStatic(m)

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
		ContentHashHex:    m.Content.Hash().String(),
		ComputedHashHex:   computed.String(),
		HashMatches:       computed == m.Hash,
		SignatureValid:    sigValid,
		SignatureError:    errStr(sigErr),
		StaticVerifyError: errStr(staticErr),
		ProtoHex:          toHex(protoBytes),
		JSON:              mustJSONString(m),
	}
}

func signBlock(ab *nom.AccountBlock, kp *wallet.KeyPair) {
	ab.Hash = ab.ComputeHash()
	ab.PublicKey = append([]byte(nil), kp.Public...)
	ab.Signature = kp.Sign(ab.Hash.Bytes())
}

func signMomentum(m *nom.Momentum, kp *wallet.KeyPair) {
	m.Hash = m.ComputeHash()
	m.PublicKey = append([]byte(nil), kp.Public...)
	m.Signature = kp.Sign(m.Hash.Bytes())
}

func generateNom() *NomVectors {
	out := &NomVectors{
		Meta:               makeMeta("nom"),
		MaxAmountDigits:    nom.MaxAmountDigits,
		MaxDescendantDepth: nom.MaxDescendantDepth,
	}

	ma := types.HashHeight{
		Hash:   types.NewHash([]byte("ack-momentum-10")),
		Height: 10,
	}

	// 1. Empty default (Amount = nil)
	emptyNil := &nom.AccountBlock{}
	emptyNil.Hash = emptyNil.ComputeHash()
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("empty_amount_nil", emptyNil))

	// 2. Empty with Amount = 0
	emptyZero := &nom.AccountBlock{Amount: big.NewInt(0)}
	emptyZero.Hash = emptyZero.ComputeHash()
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("empty_amount_zero", emptyZero))

	// 3. Genesis receive
	genesisRecv := &nom.AccountBlock{
		Version:         1,
		ChainIdentifier: 1,
		BlockType:       nom.BlockTypeGenesisReceive,
		Height:          1,
		Address:         g.User1.Address,
		Amount:          big.NewInt(0),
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
		Address:              g.User1.Address,
		ToAddress:            g.User2.Address,
		Amount:               big.NewInt(250 * g.Zexp),
		TokenStandard:        types.ZnnTokenStandard,
		FusedPlasma:          constants.AccountBlockBasePlasma,
		BasePlasma:           constants.AccountBlockBasePlasma,
		TotalPlasma:          constants.AccountBlockBasePlasma,
		ChangesHash:          types.NewHash([]byte("user1-send-changes")),
	}
	signBlock(userSend, g.User1)
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("user_send_basic", userSend))

	// 5. User send with data, PoW nonce, and max amount (2^255 - 1)
	userSendPoW := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         userSend.Hash,
		Height:               3,
		MomentumAcknowledged: ma,
		Address:              g.User1.Address,
		ToAddress:            g.User3.Address,
		Amount:               new(big.Int).Set(common.BigP255m1),
		TokenStandard:        types.QsrTokenStandard,
		Data:                 []byte("zenon-memo-payload-0123456789"),
		FusedPlasma:          10500,
		Difficulty:           15750000,
		Nonce:                nom.Nonce{Data: [8]byte{0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef}},
		BasePlasma:           21000 + 29*68,
		TotalPlasma:          21000,
		ChangesHash:          types.NewHash([]byte("user1-pow-send-changes")),
	}
	signBlock(userSendPoW, g.User1)
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("user_send_with_data_and_pow", userSendPoW))

	// 6. User receive
	userRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserReceive,
		PreviousHash:         types.ZeroHash,
		Height:               1,
		MomentumAcknowledged: ma,
		Address:              g.User2.Address,
		Amount:               big.NewInt(0),
		FromBlockHash:        userSend.Hash,
		FusedPlasma:          constants.AccountBlockBasePlasma,
		BasePlasma:           constants.AccountBlockBasePlasma,
		TotalPlasma:          constants.AccountBlockBasePlasma,
		ChangesHash:          types.NewHash([]byte("user2-recv-changes")),
	}
	signBlock(userRecv, g.User2)
	out.AccountBlocks = append(out.AccountBlocks, makeAccountBlockVector("user_receive", userRecv))

	// 7. Contract call (Plasma.Fuse)
	fuseCallData := definition.ABIPlasma.PackMethodPanic(definition.FuseMethodName, g.User2.Address)
	contractCall := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         userSendPoW.Hash,
		Height:               4,
		MomentumAcknowledged: ma,
		Address:              g.User1.Address,
		ToAddress:            types.PlasmaContract,
		Amount:               big.NewInt(100 * g.Zexp),
		TokenStandard:        types.QsrTokenStandard,
		Data:                 fuseCallData,
		FusedPlasma:          constants.EmbeddedSimplePlasma,
		BasePlasma:           constants.EmbeddedSimplePlasma,
		TotalPlasma:          constants.EmbeddedSimplePlasma,
		ChangesHash:          types.NewHash([]byte("plasma-fuse-call-changes")),
	}
	signBlock(contractCall, g.User1)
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
		ToAddress:            g.User1.Address,
		Amount:               big.NewInt(5000 * g.Zexp),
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
		ToAddress:            g.User1.Address,
		Amount:               big.NewInt(50000 * g.Zexp),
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
		Amount:               big.NewInt(0),
		FromBlockHash:        types.NewHash([]byte("sentinel-revoke-send")),
		Data:                 common.Uint64ToBytes(1), // resultSuccess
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
	wrongProducer.PublicKey = append([]byte(nil), g.User2.Public...)
	wrongProducer.Signature = g.User2.Sign(wrongProducer.Hash.Bytes())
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
		{"non_numeric_amount_silently_zero", replaceField(validSendJSON, "amount", "not-a-number")},
		{"amount_exceeds_max_digits", replaceField(validSendJSON, "amount", strings.Repeat("9", nom.MaxAmountDigits+1))},
		{"bad_nonce_length", replaceField(validSendJSON, "nonce", "001122")},
		{"null_descendant_rejected", replaceField(validSendJSON, "descendantBlocks", []interface{}{nil})},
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
		if err == nil && decoded.Amount != nil {
			c.DecodedAmount = decoded.Amount.String()
		}
		out.AccountBlockJSONEdge = append(out.AccountBlockJSONEdge, c)
	}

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
		ContentHashHex: sortedContent.Hash().String(),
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
	signMomentum(mV1Content, g.Pillar1)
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
	signMomentum(mV1WithPrices, g.Pillar1)
	if mV1WithPrices.Hash != mV1Content.Hash {
		panic("v1 momentum ComputeHash should ignore NextFusionPrice/NextWorkPrice")
	}
	out.Momentums = append(out.Momentums, makeMomentumVector("v1_prices_ignored_in_hash", mV1WithPrices))

	// v2 Dynamic Plasma floor prices
	mV2Floor := &nom.Momentum{
		Version:         nom.DynamicPlasmaMomentumVersion,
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
	signMomentum(mV2Floor, g.Pillar2)
	out.Momentums = append(out.Momentums, makeMomentumVector("v2_dynamic_plasma_floor", mV2Floor))

	// v2 Dynamic Plasma elevated prices
	mV2Elevated := &nom.Momentum{
		Version:         nom.DynamicPlasmaMomentumVersion,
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
	signMomentum(mV2Elevated, g.Pillar3)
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
	dm1Proto, _ := dm1.Momentum.Serialize()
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
	dm2Proto, _ := dm2.Momentum.Serialize()
	out.DetailedMomentums = append(out.DetailedMomentums, DetailedMomentumVector{
		Name:             "v2_detailed_momentum",
		MomentumHash:     dm2.Momentum.Hash.String(),
		MomentumProtoHex: toHex(dm2Proto),
		BlockHashes:      []string{userSend.Hash.String(), userRecv.Hash.String()},
		JSON:             mustJSONString(dm2),
	})

	return out
}
