package main

import (
	"bytes"
	"crypto/ed25519"
	"encoding/binary"
	"fmt"
	"math/big"
	"time"

	"github.com/ethereum/go-ethereum/rlp"

	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/protocol"
)

type RLPVectors struct {
	Meta                     VectorMeta                 `json:"meta"`
	Primitives               RLPPrimitivesSection       `json:"primitives"`
	AccountBlocks            []RLPAccountBlockVector    `json:"account_blocks"`
	AccountBlockEncodeErrors []RLPEncodeErrorVector     `json:"account_block_encode_errors"`
	Momentums                []RLPMomentumVector        `json:"momentums"`
	DetailedMomentums        []RLPDetailedMomentumVec   `json:"detailed_momentums"`
	DetailedMomentumBatches  []RLPDetailedBatchVec      `json:"detailed_momentum_batches"`
	MalformedDetailedRLP     []RLPMalformedDetailedVec  `json:"malformed_detailed_momentum_rlp"`
	P2PMessages              []RLPP2PMessageVector      `json:"p2p_eth61_messages"`
}

type RLPPrimitivesSection struct {
	HashHeights    []RLPHashHeightVector    `json:"hash_heights"`
	AccountHeaders []RLPAccountHeaderVector `json:"account_headers"`
	Nonces         []RLPNonceVector         `json:"nonces"`
}

type RLPHashHeightVector struct {
	Name   string `json:"name"`
	Hash   string `json:"hash"`
	Height uint64 `json:"height"`
	RLPHex string `json:"rlp_hex"`
}

type RLPAccountHeaderVector struct {
	Name    string `json:"name"`
	Address string `json:"address"`
	Hash    string `json:"hash"`
	Height  uint64 `json:"height"`
	RLPHex  string `json:"rlp_hex"`
}

type RLPNonceVector struct {
	Name     string `json:"name"`
	NonceHex string `json:"nonce_hex"`
	RLPHex   string `json:"rlp_hex"`
}

type RLPAccountBlockVector struct {
	Name             string             `json:"name"`
	Description      string             `json:"description"`
	Fields           AccountBlockFields `json:"fields"`
	AmountIsNilInput bool               `json:"amount_is_nil_input"`
	DescendantCount  int                `json:"descendant_count"`
	RLPHex           string             `json:"rlp_hex"`
	ProtoHex         string             `json:"proto_hex"`
}

type RLPEncodeErrorVector struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	AmountDec   string `json:"amount_dec"`
	Error       string `json:"error"`
}

type RLPMomentumVector struct {
	Name                     string         `json:"name"`
	Description              string         `json:"description"`
	Fields                   MomentumFields `json:"fields"`
	CachedTimestampPopulated bool           `json:"cached_timestamp_populated"`
	CachedProducerPopulated  bool           `json:"cached_producer_populated"`
	RLPHex                   string         `json:"rlp_hex"`
	ProtoHex                 string         `json:"proto_hex"`
}

type RLPDetailedMomentumVec struct {
	Name              string `json:"name"`
	Description       string `json:"description"`
	MomentumHeight    uint64 `json:"momentum_height"`
	MomentumVersion   uint64 `json:"momentum_version"`
	AccountBlockCount int    `json:"account_block_count"`
	MomentumRLPHex    string `json:"momentum_rlp_hex"`
	RLPHex            string `json:"rlp_hex"`
}

type RLPDetailedBatchVec struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	Count       int    `json:"count"`
	RLPHex      string `json:"rlp_hex"`
}

type RLPMalformedDetailedVec struct {
	Name        string  `json:"name"`
	RLPHex      string  `json:"rlp_hex"`
	SingleOK    bool    `json:"single_ok"`
	SingleError *string `json:"single_error,omitempty"`
	BatchOK     bool    `json:"batch_ok"`
	BatchLen    int     `json:"batch_len"`
	BatchError  *string `json:"batch_error,omitempty"`
}

type RLPP2PMessageVector struct {
	Name           string                 `json:"name"`
	Code           uint32                 `json:"code"`
	MsgType        string                 `json:"msg_type"`
	Description    string                 `json:"description"`
	PayloadSummary map[string]interface{} `json:"payload_summary"`
	RLPHex         string                 `json:"rlp_hex"`
	RLPLen         uint32                 `json:"rlp_len"`
	Libp2pFrameHex string                 `json:"libp2p_frame_hex"`
}

// Mirror unexported protocol wire structs (exact field order & types from protocol/protocol.go).
type wireStatusData struct {
	ProtocolVersion uint32
	NetworkId       uint32
	TD              uint64
	CurrentBlock    types.Hash
	GenesisBlock    types.Hash
}

type wireGetBlockHashesData struct {
	Hash   types.Hash
	Amount uint64
}

type wireGetBlockHashesFromNumberData struct {
	Number uint64
	Amount uint64
}

func makeLibp2pFrame(code uint32, rlpPayload []byte) []byte {
	frame := make([]byte, 8+len(rlpPayload))
	binary.BigEndian.PutUint32(frame[0:4], code)
	binary.BigEndian.PutUint32(frame[4:8], uint32(len(rlpPayload)))
	copy(frame[8:], rlpPayload)
	return frame
}

func rlpEncodeMust(v interface{}) []byte {
	b, err := rlp.EncodeToBytes(v)
	if err != nil {
		panic(fmt.Sprintf("rlp.EncodeToBytes(%T): %v", v, err))
	}
	return b
}

func rlpAccountBlockVec(name, desc string, blk *nom.AccountBlock) RLPAccountBlockVector {
	amountNil := blk.Amount == nil
	rlpBytes := rlpEncodeMust(blk)

	// Verify roundtrip decode + re-encode byte identity.
	var decoded nom.AccountBlock
	if err := rlp.DecodeBytes(rlpBytes, &decoded); err != nil {
		panic(fmt.Sprintf("rlp decode AccountBlock %s: %v", name, err))
	}
	reencoded := rlpEncodeMust(&decoded)
	if !bytes.Equal(rlpBytes, reencoded) {
		panic(fmt.Sprintf("rlp AccountBlock %s re-encode mismatch: %x != %x", name, rlpBytes, reencoded))
	}

	protoBytes, err := blk.Serialize()
	if err != nil {
		panic(fmt.Sprintf("proto serialize AccountBlock %s: %v", name, err))
	}
	return RLPAccountBlockVector{
		Name:             name,
		Description:      desc,
		Fields:           extractAccountBlockFields(blk),
		AmountIsNilInput: amountNil,
		DescendantCount:  len(blk.DescendantBlocks),
		RLPHex:           toHex(rlpBytes),
		ProtoHex:         toHex(protoBytes),
	}
}

func extractMomentumFields(m *nom.Momentum) MomentumFields {
	content := make([]AccountHeaderField, len(m.Content))
	for i, h := range m.Content {
		content[i] = AccountHeaderField{
			Address: h.Address.String(),
			Hash:    h.HashHeight.Hash.String(),
			Height:  h.HashHeight.Height,
		}
	}
	return MomentumFields{
		Version:         m.Version,
		ChainIdentifier: m.ChainIdentifier,
		Hash:            m.Hash.String(),
		PreviousHash:    m.PreviousHash.String(),
		Height:          m.Height,
		TimestampUnix:   m.TimestampUnix,
		DataHex:         toHex(m.Data),
		Content:         content,
		ChangesHash:     m.ChangesHash.String(),
		PublicKeyHex:    toHex(m.PublicKey),
		SignatureHex:    toHex(m.Signature),
		NextFusionPrice: m.NextFusionPrice,
		NextWorkPrice:   m.NextWorkPrice,
	}
}

func rlpMomentumVec(name, desc string, m *nom.Momentum, cachedTS, cachedProd bool) RLPMomentumVector {
	rlpBytes := rlpEncodeMust(m)

	var decoded nom.Momentum
	if err := rlp.DecodeBytes(rlpBytes, &decoded); err != nil {
		panic(fmt.Sprintf("rlp decode Momentum %s: %v", name, err))
	}
	reencoded := rlpEncodeMust(&decoded)
	if !bytes.Equal(rlpBytes, reencoded) {
		panic(fmt.Sprintf("rlp Momentum %s re-encode mismatch: %x != %x", name, rlpBytes, reencoded))
	}
	if decoded.Version != m.Version || decoded.Height != m.Height ||
		decoded.NextFusionPrice != m.NextFusionPrice || decoded.NextWorkPrice != m.NextWorkPrice ||
		decoded.Hash != m.Hash || decoded.PreviousHash != m.PreviousHash {
		panic(fmt.Sprintf("rlp Momentum %s field mismatch after decode", name))
	}

	protoBytes, err := m.Serialize()
	if err != nil {
		panic(fmt.Sprintf("proto serialize Momentum %s: %v", name, err))
	}
	return RLPMomentumVector{
		Name:                     name,
		Description:              desc,
		Fields:                   extractMomentumFields(m),
		CachedTimestampPopulated: cachedTS,
		CachedProducerPopulated:  cachedProd,
		RLPHex:                   toHex(rlpBytes),
		ProtoHex:                 toHex(protoBytes),
	}
}

func generateRLP() *RLPVectors {
	out := &RLPVectors{
		Meta: makeMeta("rlp"),
	}

	// Deterministic Ed25519 keys for RLP signing
	seedA := make([]byte, ed25519.SeedSize)
	seedB := make([]byte, ed25519.SeedSize)
	for i := range seedA {
		seedA[i] = byte(0x31 + i)
		seedB[i] = byte(0x71 + i)
	}
	privA := ed25519.NewKeyFromSeed(seedA)
	pubA := privA.Public().(ed25519.PublicKey)
	addrA := types.PubKeyToAddress(pubA)

	privB := ed25519.NewKeyFromSeed(seedB)
	pubB := privB.Public().(ed25519.PublicKey)
	addrB := types.PubKeyToAddress(pubB)

	hash1 := types.NewHash([]byte("rlp-hash-1"))
	hash2 := types.NewHash([]byte("rlp-hash-2"))
	hash3 := types.NewHash([]byte("rlp-hash-3"))
	genesisHash := types.NewHash([]byte("rlp-genesis-hash"))

	// 1. Primitives: HashHeight, AccountHeader, Nonce
	hhCases := []struct {
		name string
		val  types.HashHeight
	}{
		{"zero", types.ZeroHashHeight},
		{"height_1", types.HashHeight{Hash: hash1, Height: 1}},
		{"height_u64_max", types.HashHeight{Hash: hash2, Height: ^uint64(0)}},
	}
	for _, c := range hhCases {
		raw := rlpEncodeMust(c.val)
		var dec types.HashHeight
		if err := rlp.DecodeBytes(raw, &dec); err != nil || dec != c.val {
			panic(fmt.Sprintf("HashHeight RLP roundtrip failed for %s: %v", c.name, err))
		}
		out.Primitives.HashHeights = append(out.Primitives.HashHeights, RLPHashHeightVector{
			Name:   c.name,
			Hash:   c.val.Hash.String(),
			Height: c.val.Height,
			RLPHex: toHex(raw),
		})
	}

	ahCases := []struct {
		name string
		val  types.AccountHeader
	}{
		{"zero", types.AccountHeader{}},
		{"user_header", types.AccountHeader{Address: addrA, HashHeight: types.HashHeight{Hash: hash1, Height: 42}}},
		{"embedded_header", types.AccountHeader{Address: types.PillarContract, HashHeight: types.HashHeight{Hash: hash2, Height: 1000}}},
	}
	for _, c := range ahCases {
		raw := rlpEncodeMust(c.val)
		var dec types.AccountHeader
		if err := rlp.DecodeBytes(raw, &dec); err != nil || dec != c.val {
			panic(fmt.Sprintf("AccountHeader RLP roundtrip failed for %s: %v", c.name, err))
		}
		out.Primitives.AccountHeaders = append(out.Primitives.AccountHeaders, RLPAccountHeaderVector{
			Name:    c.name,
			Address: c.val.Address.String(),
			Hash:    c.val.HashHeight.Hash.String(),
			Height:  c.val.HashHeight.Height,
			RLPHex:  toHex(raw),
		})
	}

	nonceCases := []struct {
		name string
		val  nom.Nonce
	}{
		{"zero", nom.Nonce{}},
		{"sequential", nom.Nonce{Data: [8]byte{0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08}}},
		{"all_ff", nom.Nonce{Data: [8]byte{0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff}}},
	}
	for _, c := range nonceCases {
		raw := rlpEncodeMust(c.val)
		var dec nom.Nonce
		if err := rlp.DecodeBytes(raw, &dec); err != nil || dec != c.val {
			panic(fmt.Sprintf("Nonce RLP roundtrip failed for %s: %v", c.name, err))
		}
		out.Primitives.Nonces = append(out.Primitives.Nonces, RLPNonceVector{
			Name:     c.name,
			NonceHex: toHex(c.val.Data[:]),
			RLPHex:   toHex(raw),
		})
	}

	// 2. AccountBlock RLP vectors (including minimal BE Amount boundaries & descendants)
	out.AccountBlocks = append(out.AccountBlocks, rlpAccountBlockVec(
		"empty_nil_amount",
		"Zero AccountBlock with Amount == nil (encodes Amount as RLP empty string 0x80)",
		&nom.AccountBlock{},
	))
	out.AccountBlocks = append(out.AccountBlocks, rlpAccountBlockVec(
		"zero_amount",
		"Zero AccountBlock with Amount == 0 (identical RLP bytes to nil Amount)",
		&nom.AccountBlock{Amount: big.NewInt(0)},
	))

	u64Max := new(big.Int).SetUint64(^uint64(0))
	i256Max := new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 255), big.NewInt(1))
	u256Max := new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 256), big.NewInt(1))
	amountBoundaries := []struct {
		name string
		val  *big.Int
	}{
		{"amount_1", big.NewInt(1)},
		{"amount_127", big.NewInt(127)},
		{"amount_128", big.NewInt(128)},
		{"amount_255", big.NewInt(255)},
		{"amount_256", big.NewInt(256)},
		{"amount_u64_max", u64Max},
		{"amount_i256_max", i256Max},
		{"amount_u256_max", u256Max},
	}
	for _, ab := range amountBoundaries {
		blk := &nom.AccountBlock{
			Version:         1,
			ChainIdentifier: 1,
			BlockType:       nom.BlockTypeUserSend,
			Height:          1,
			Address:         addrA,
			ToAddress:       addrB,
			TokenStandard:   types.ZnnTokenStandard,
			Amount:          new(big.Int).Set(ab.val),
		}
		blk.Hash = blk.ComputeHash()
		out.AccountBlocks = append(out.AccountBlocks, rlpAccountBlockVec(
			ab.name,
			fmt.Sprintf("Minimal big-endian unsigned RLP encoding for Amount = %s", ab.val.String()),
			blk,
		))
	}

	// Populated UserSend block
	userSend := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         hash1,
		Height:               5,
		MomentumAcknowledged: types.HashHeight{Hash: hash2, Height: 100},
		Address:              addrA,
		ToAddress:            addrB,
		Amount:               big.NewInt(123456789000),
		TokenStandard:        types.ZnnTokenStandard,
		Data:                 []byte("hello-rlp-send"),
		FusedPlasma:          21000,
		Difficulty:           75000000,
		Nonce:                nom.Nonce{Data: [8]byte{0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80}},
		BasePlasma:           21000,
		TotalPlasma:          42000,
		ChangesHash:          hash3,
		PublicKey:            pubA,
	}
	userSend.Hash = userSend.ComputeHash()
	userSend.Signature = ed25519.Sign(privA, userSend.Hash.Bytes())
	out.AccountBlocks = append(out.AccountBlocks, rlpAccountBlockVec(
		"user_send_populated",
		"Fully populated signed UserSend block with Nonce, Data, plasma fields, and ChangesHash",
		userSend,
	))

	// Populated UserReceive block
	userRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserReceive,
		PreviousHash:         types.ZeroHash,
		Height:               1,
		MomentumAcknowledged: types.HashHeight{Hash: hash2, Height: 101},
		Address:              addrB,
		Amount:               big.NewInt(0),
		FromBlockHash:        userSend.Hash,
		FusedPlasma:          21000,
		BasePlasma:           21000,
		TotalPlasma:          21000,
		ChangesHash:          types.NewHash([]byte("recv-changes")),
		PublicKey:            pubB,
	}
	userRecv.Hash = userRecv.ComputeHash()
	userRecv.Signature = ed25519.Sign(privB, userRecv.Hash.Bytes())
	out.AccountBlocks = append(out.AccountBlocks, rlpAccountBlockVec(
		"user_receive_populated",
		"Signed UserReceive referencing userSend.Hash",
		userRecv,
	))

	// ContractReceive with 2 ContractSend descendants
	desc1 := &nom.AccountBlock{
		Version:         1,
		ChainIdentifier: 1,
		BlockType:       nom.BlockTypeContractSend,
		PreviousHash:    hash1,
		Height:          10,
		Address:         types.SentinelContract,
		ToAddress:       addrA,
		TokenStandard:   types.ZnnTokenStandard,
		Amount:          big.NewInt(5000_00000000),
		Data:            []byte{},
	}
	desc1.Hash = desc1.ComputeHash()
	desc2 := &nom.AccountBlock{
		Version:         1,
		ChainIdentifier: 1,
		BlockType:       nom.BlockTypeContractSend,
		PreviousHash:    desc1.Hash,
		Height:          11,
		Address:         types.SentinelContract,
		ToAddress:       addrA,
		TokenStandard:   types.QsrTokenStandard,
		Amount:          big.NewInt(50000_00000000),
		Data:            []byte{},
	}
	desc2.Hash = desc2.ComputeHash()
	contractRecv := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeContractReceive,
		PreviousHash:         desc2.Hash,
		Height:               12,
		MomentumAcknowledged: types.HashHeight{Hash: hash3, Height: 200},
		Address:              types.SentinelContract,
		Amount:               big.NewInt(0),
		FromBlockHash:        userSend.Hash,
		DescendantBlocks:     []*nom.AccountBlock{desc1, desc2},
		Data:                 []byte{0, 0, 0, 0, 0, 0, 0, 1},
		ChangesHash:          types.NewHash([]byte("sentinel-revoke-changes")),
	}
	contractRecv.Hash = contractRecv.ComputeHash()
	out.AccountBlocks = append(out.AccountBlocks, rlpAccountBlockVec(
		"contract_receive_with_descendants",
		"ContractReceive carrying 2 ContractSend descendants in DescendantBlocks",
		contractRecv,
	))

	// Negative Amount encode rejection (L1)
	negBlk := &nom.AccountBlock{
		Version: 1,
		Amount:  big.NewInt(-1),
	}
	if _, err := rlp.EncodeToBytes(negBlk); err == nil {
		panic("expected rlp.EncodeToBytes to reject negative AccountBlock.Amount")
	} else {
		out.AccountBlockEncodeErrors = append(out.AccountBlockEncodeErrors, RLPEncodeErrorVector{
			Name:        "negative_amount_minus_1",
			Description: "RLP integers are strictly unsigned; go-ethereum/rlp rejects negative *big.Int on encode",
			AmountDec:   "-1",
			Error:       err.Error(),
		})
	}

	// 3. Momentum RLP vectors (v1, v2, rlp:"optional" trailing zero trimming, rlp:"-" skipped fields)
	makeMomentum := func(version uint64, height uint64, tsUnix uint64, nextFusion, nextWork uint64, content nom.MomentumContent, data []byte) *nom.Momentum {
		m := &nom.Momentum{
			Version:         version,
			ChainIdentifier: 1,
			PreviousHash:    hash1,
			Height:          height,
			TimestampUnix:   tsUnix,
			Data:            data,
			Content:         content,
			ChangesHash:     hash2,
			PublicKey:       pubA,
			NextFusionPrice: nextFusion,
			NextWorkPrice:   nextWork,
		}
		m.Hash = m.ComputeHash()
		m.Signature = ed25519.Sign(privA, m.Hash.Bytes())
		return m
	}

	mV1Zero := makeMomentum(1, 100, 1700000000, 0, 0, nil, nil)
	v1ZeroVec := rlpMomentumVec(
		"v1_zero_prices_trimmed",
		"Momentum v1 with NextFusionPrice=0, NextWorkPrice=0 (both rlp:\"optional\" trailing zeros omitted)",
		mV1Zero, false, false,
	)
	out.Momentums = append(out.Momentums, v1ZeroVec)

	mV1Cached := makeMomentum(1, 100, 1700000000, 0, 0, nil, nil)
	tsCached := time.Unix(1700000000, 0).UTC()
	mV1Cached.Timestamp = &tsCached
	_ = mV1Cached.Producer() // populates cached unexported `producer` (`rlp:"-"`)
	v1CachedVec := rlpMomentumVec(
		"v1_cached_fields_ignored",
		"Same Momentum v1 with cached Timestamp and producer populated; rlp:\"-\" guarantees byte-identical RLP",
		mV1Cached, true, true,
	)
	if v1CachedVec.RLPHex != v1ZeroVec.RLPHex {
		panic("cached Timestamp/producer affected Momentum RLP encoding")
	}
	out.Momentums = append(out.Momentums, v1CachedVec)

	mV2ZeroZero := makeMomentum(2, 500000, 1700500000, 0, 0, nil, nil)
	out.Momentums = append(out.Momentums, rlpMomentumVec(
		"v2_zero_zero_trimmed",
		"Momentum v2 with (NextFusionPrice=0, NextWorkPrice=0): both trailing optional zeros trimmed",
		mV2ZeroZero, false, false,
	))

	mV2FusionOnly := makeMomentum(2, 500001, 1700500010, 1000, 0, nil, nil)
	out.Momentums = append(out.Momentums, rlpMomentumVec(
		"v2_fusion_nonzero_work_zero",
		"Momentum v2 with (NextFusionPrice=1000, NextWorkPrice=0): NextFusionPrice encoded, trailing NextWorkPrice=0 trimmed",
		mV2FusionOnly, false, false,
	))

	mV2WorkOnly := makeMomentum(2, 500002, 1700500020, 0, 1000, nil, nil)
	out.Momentums = append(out.Momentums, rlpMomentumVec(
		"v2_fusion_zero_work_nonzero",
		"Momentum v2 with (NextFusionPrice=0, NextWorkPrice=1000): NextFusionPrice=0 MUST be encoded (0x80) because non-zero NextWorkPrice follows",
		mV2WorkOnly, false, false,
	))

	contentTwo := nom.MomentumContent{
		{Address: userSend.Address, HashHeight: userSend.Identifier()},
		{Address: contractRecv.Address, HashHeight: contractRecv.Identifier()},
	}
	mV2Populated := makeMomentum(2, 500003, 1700500030, 15250, 3400, contentTwo, []byte("dp-v2-momentum"))
	out.Momentums = append(out.Momentums, rlpMomentumVec(
		"v2_populated_with_content",
		"Momentum v2 with both prices non-zero (15250, 3400), Data, and 2 AccountHeader Content entries",
		mV2Populated, false, false,
	))

	// 4. DetailedMomentum RLP vectors & batches
	dmEmptyV1 := &nom.DetailedMomentum{
		Momentum:      mV1Zero,
		AccountBlocks: nil,
	}
	dmPopulatedV2 := &nom.DetailedMomentum{
		Momentum:      mV2Populated,
		AccountBlocks: []*nom.AccountBlock{userSend, contractRecv},
	}

	for _, dmc := range []struct {
		name string
		desc string
		dm   *nom.DetailedMomentum
	}{
		{"empty_account_blocks_v1", "DetailedMomentum v1 with empty AccountBlocks list", dmEmptyV1},
		{"populated_v2_with_blocks", "DetailedMomentum v2 with UserSend and ContractReceive (with 2 descendants)", dmPopulatedV2},
	} {
		raw := rlpEncodeMust(dmc.dm)
		var dec nom.DetailedMomentum
		if err := rlp.DecodeBytes(raw, &dec); err != nil {
			panic(fmt.Sprintf("DetailedMomentum RLP decode %s: %v", dmc.name, err))
		}
		if !bytes.Equal(raw, rlpEncodeMust(&dec)) {
			panic(fmt.Sprintf("DetailedMomentum RLP roundtrip mismatch for %s", dmc.name))
		}
		out.DetailedMomentums = append(out.DetailedMomentums, RLPDetailedMomentumVec{
			Name:              dmc.name,
			Description:       dmc.desc,
			MomentumHeight:    dmc.dm.Momentum.Height,
			MomentumVersion:   dmc.dm.Momentum.Version,
			AccountBlockCount: len(dmc.dm.AccountBlocks),
			MomentumRLPHex:    toHex(rlpEncodeMust(dmc.dm.Momentum)),
			RLPHex:            toHex(raw),
		})
	}

	dmBatch := []*nom.DetailedMomentum{dmEmptyV1, dmPopulatedV2}
	dmBatchRLP := rlpEncodeMust(dmBatch)
	var dmBatchDec []*nom.DetailedMomentum
	if err := rlp.DecodeBytes(dmBatchRLP, &dmBatchDec); err != nil || len(dmBatchDec) != 2 {
		panic(fmt.Sprintf("DetailedMomentum batch RLP roundtrip failed: %v", err))
	}
	out.DetailedMomentumBatches = append(out.DetailedMomentumBatches, RLPDetailedBatchVec{
		Name:        "batch_two_detailed_momentums",
		Description: "RLP list of 2 DetailedMomentum items (v1 empty + v2 populated), matching BlocksMsg wire format",
		Count:       len(dmBatch),
		RLPHex:      toHex(dmBatchRLP),
	})

	// Malformed / nil DetailedMomentum RLP payloads (from protocol/handler_decode_test.go:26-58)
	malformedCases := []struct {
		name    string
		payload []byte
	}{
		{"empty_string", []byte{0x80}},
		{"empty_list", []byte{0xC0}},
		{"list_holding_empty_string", []byte{0xC1, 0x80}},
		{"list_holding_empty_list", []byte{0xC1, 0xC0}},
		{"two_empty_lists", []byte{0xC2, 0xC0, 0xC0}},
		{"nested_empty_lists", []byte{0xC3, 0xC2, 0xC0, 0xC0}},
	}
	for _, mc := range malformedCases {
		var single *nom.DetailedMomentum
		sErr := rlp.DecodeBytes(mc.payload, &single)
		if sErr == nil && (single == nil || single.Momentum == nil) {
			panic(fmt.Sprintf("unexpected nil DetailedMomentum without error for %s", mc.name))
		}
		var batch []*nom.DetailedMomentum
		bErr := rlp.DecodeBytes(mc.payload, &batch)
		if bErr == nil {
			for i, el := range batch {
				if el == nil || el.Momentum == nil {
					panic(fmt.Sprintf("unexpected nil element %d without error for %s", i, mc.name))
				}
			}
		}
		out.MalformedDetailedRLP = append(out.MalformedDetailedRLP, RLPMalformedDetailedVec{
			Name:        mc.name,
			RLPHex:      toHex(mc.payload),
			SingleOK:    sErr == nil,
			SingleError: errStr(sErr),
			BatchOK:     bErr == nil,
			BatchLen:    len(batch),
			BatchError:  errStr(bErr),
		})
	}

	// 5. All 9 P2P eth/61 messages + libp2p /znn/eth/1 framing ([be_u32(code) || be_u32(len) || rlp])
	addP2P := func(name string, code uint32, msgType, desc string, payload interface{}, summary map[string]interface{}) {
		raw := rlpEncodeMust(payload)
		frame := makeLibp2pFrame(code, raw)
		out.P2PMessages = append(out.P2PMessages, RLPP2PMessageVector{
			Name:           name,
			Code:           code,
			MsgType:        msgType,
			Description:    desc,
			PayloadSummary: summary,
			RLPHex:         toHex(raw),
			RLPLen:         uint32(len(raw)),
			Libp2pFrameHex: toHex(frame),
		})
	}

	status := wireStatusData{
		ProtocolVersion: uint32(protocol.ProtocolVersions[0]),
		NetworkId:       1,
		TD:              500003,
		CurrentBlock:    mV2Populated.Hash,
		GenesisBlock:    genesisHash,
	}
	addP2P("status_msg", uint32(protocol.StatusMsg), "StatusMsg", "eth/61 handshake statusData", status, map[string]interface{}{
		"protocol_version": status.ProtocolVersion,
		"network_id":       status.NetworkId,
		"td":               status.TD,
		"current_block":    status.CurrentBlock.String(),
		"genesis_block":    status.GenesisBlock.String(),
	})

	newHashes := []types.Hash{hash1, hash2}
	addP2P("new_block_hashes_msg", uint32(protocol.NewBlockHashesMsg), "NewBlockHashesMsg", "Announce 2 momentum hashes", newHashes, map[string]interface{}{
		"hashes": []string{hash1.String(), hash2.String()},
	})

	txBatch := []*nom.AccountBlock{userSend, userRecv}
	addP2P("tx_msg", uint32(protocol.TxMsg), "TxMsg", "Broadcast 2 AccountBlocks (UserSend + UserReceive)", txBatch, map[string]interface{}{
		"block_hashes": []string{userSend.Hash.String(), userRecv.Hash.String()},
	})

	getHashes := wireGetBlockHashesData{Hash: hash3, Amount: 192}
	addP2P("get_block_hashes_msg", uint32(protocol.GetBlockHashesMsg), "GetBlockHashesMsg", "Request 192 hashes starting from hash3", getHashes, map[string]interface{}{
		"hash":   getHashes.Hash.String(),
		"amount": getHashes.Amount,
	})

	blockHashes := []types.Hash{hash1, hash2, hash3}
	addP2P("block_hashes_msg", uint32(protocol.BlockHashesMsg), "BlockHashesMsg", "Reply with 3 momentum hashes", blockHashes, map[string]interface{}{
		"hashes": []string{hash1.String(), hash2.String(), hash3.String()},
	})

	getBlocks := []types.Hash{mV1Zero.Hash, mV2Populated.Hash}
	addP2P("get_blocks_msg", uint32(protocol.GetBlocksMsg), "GetBlocksMsg", "Request 2 DetailedMomentums by hash", getBlocks, map[string]interface{}{
		"hashes": []string{mV1Zero.Hash.String(), mV2Populated.Hash.String()},
	})

	addP2P("blocks_msg", uint32(protocol.BlocksMsg), "BlocksMsg", "Reply with 2 DetailedMomentums (v1 + v2)", dmBatch, map[string]interface{}{
		"momentum_hashes": []string{mV1Zero.Hash.String(), mV2Populated.Hash.String()},
	})

	addP2P("new_block_msg", uint32(protocol.NewBlockMsg), "NewBlockMsg", "Broadcast single DetailedMomentum v2", dmPopulatedV2, map[string]interface{}{
		"momentum_hash":       dmPopulatedV2.Momentum.Hash.String(),
		"account_block_count": len(dmPopulatedV2.AccountBlocks),
	})

	getFromNum := wireGetBlockHashesFromNumberData{Number: 1000, Amount: 192}
	addP2P("get_block_hashes_from_number_msg", uint32(protocol.GetBlockHashesFromNumberMsg), "GetBlockHashesFromNumberMsg", "Request 192 hashes starting at momentum height 1000", getFromNum, map[string]interface{}{
		"number": getFromNum.Number,
		"amount": getFromNum.Amount,
	})

	return out
}
