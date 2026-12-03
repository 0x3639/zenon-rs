package bench

import (
	"crypto/ed25519"
	"encoding/base64"
	"encoding/binary"
	"math/big"
	"testing"

	"github.com/ethereum/go-ethereum/rlp"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/common/db"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/dp"
	"github.com/zenon-network/go-zenon/vm/embedded/definition"
	"github.com/zenon-network/go-zenon/wallet"
)

func makeTestAccountBlock() *nom.AccountBlock {
	addr := types.ParseAddressPanic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz")
	toAddr := types.StakeContract
	data, err := definition.ABIStake.PackMethod(definition.StakeMethodName, int64(2592000))
	if err != nil {
		panic(err)
	}
	seed := make([]byte, ed25519.SeedSize)
	for i := range seed {
		seed[i] = byte(i + 1)
	}
	priv := ed25519.NewKeyFromSeed(seed)
	pub := priv.Public().(ed25519.PublicKey)

	ab := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      1,
		BlockType:            nom.BlockTypeUserSend,
		Address:              addr,
		Height:               42,
		PreviousHash:         types.HexToHashPanic("1111111111111111111111111111111111111111111111111111111111111111"),
		MomentumAcknowledged: types.HashHeight{Hash: types.HexToHashPanic("2222222222222222222222222222222222222222222222222222222222222222"), Height: 100000},
		ToAddress:            toAddr,
		Amount:               big.NewInt(100000000),
		TokenStandard:        types.ZnnTokenStandard,
		FromBlockHash:        types.ZeroHash,
		Data:                 data,
		FusedPlasma:          21000,
		Difficulty:           0,
		Nonce:                nom.Nonce{Data: [8]byte{1, 2, 3, 4, 5, 6, 7, 8}},
		BasePlasma:           21000,
		TotalPlasma:          21000,
		ChangesHash:          types.HexToHashPanic("3333333333333333333333333333333333333333333333333333333333333333"),
		PublicKey:            pub,
	}
	ab.Hash = ab.ComputeHash()
	ab.Signature = ed25519.Sign(priv, ab.Hash.Bytes())
	return ab
}

func makeTestMomentum(numBlocks int) *nom.Momentum {
	seed := make([]byte, ed25519.SeedSize)
	for i := range seed {
		seed[i] = byte(i + 33)
	}
	priv := ed25519.NewKeyFromSeed(seed)
	pub := priv.Public().(ed25519.PublicKey)

	content := make(nom.MomentumContent, numBlocks)
	for i := 0; i < numBlocks; i++ {
		var h types.Hash
		binary.BigEndian.PutUint64(h[:8], uint64(i+1))
		content[i] = &types.AccountHeader{
			Address: types.ParseAddressPanic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz"),
			HashHeight: types.HashHeight{
				Hash:   h,
				Height: uint64(i + 10),
			},
		}
	}
	m := &nom.Momentum{
		Version:         1,
		ChainIdentifier: 1,
		PreviousHash:    types.HexToHashPanic("4444444444444444444444444444444444444444444444444444444444444444"),
		Height:          100001,
		TimestampUnix:   1700000000,
		Data:            []byte{},
		Content:         content,
		ChangesHash:     types.HexToHashPanic("5555555555555555555555555555555555555555555555555555555555555555"),
		PublicKey:       pub,
	}
	m.Hash = m.ComputeHash()
	m.Signature = ed25519.Sign(priv, m.Hash.Bytes())
	return m
}

func makeTestPatch(entries int, valLen int) db.Patch {
	p := db.NewPatch()
	val := make([]byte, valLen)
	for i := range val {
		val[i] = byte(i*31 + 7)
	}
	for i := 0; i < entries; i++ {
		k := make([]byte, 34)
		k[0] = byte(i%9 + 1)
		binary.BigEndian.PutUint64(k[1:9], uint64(i)*0x9e3779b97f4a7c15)
		binary.BigEndian.PutUint64(k[9:17], uint64(i))
		if i%11 == 10 {
			p.Delete(k)
		} else {
			p.Put(k, val)
		}
	}
	return p
}

// 1. BigInt 256-bit add / mul / div & dp::next_resource_price
func BenchmarkBigInt256Add(b *testing.B) {
	x, _ := new(big.Int).SetString("f123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", 16)
	y, _ := new(big.Int).SetString("0edcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210", 16)
	var sink *big.Int
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = new(big.Int).Add(x, y)
	}
	_ = sink
}

func BenchmarkBigInt256Mul(b *testing.B) {
	x, _ := new(big.Int).SetString("f123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", 16)
	y, _ := new(big.Int).SetString("8edcba9876543210fedcba9876543210fedcba9876543210fedcba9876543211", 16)
	var sink *big.Int
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = new(big.Int).Mul(x, y)
	}
	_ = sink
}

func BenchmarkBigInt512Div256(b *testing.B) {
	x, _ := new(big.Int).SetString("f123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", 16)
	y, _ := new(big.Int).SetString("8edcba9876543210fedcba9876543210fedcba9876543210fedcba9876543211", 16)
	prod := new(big.Int).Mul(x, y)
	denom, _ := new(big.Int).SetString("3141592653589793238462643383279502884197169399375105820974944592", 16)
	var sink *big.Int
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = new(big.Int).Div(prod, denom)
	}
	_ = sink
}

func BenchmarkDpNextResourcePrice(b *testing.B) {
	ctxMom := &nom.Momentum{NextFusionPrice: 12500, NextWorkPrice: 15000}
	cfg := &definition.PlasmaVariables{
		MaxBasePlasmaInMomentum: 2100000,
		FusedPlasmaTarget:       1050000,
		PowPlasmaTarget:         420000,
		MaxPriceChangePercent:   12,
		PriceChangeDenominator:  8,
	}
	d := dp.NewDynamicPlasma(ctxMom, cfg)
	var sink uint64
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if i&1 == 0 {
			sink ^= d.NextFusionPrice(1680000)
		} else {
			sink ^= d.NextFusionPrice(420000)
		}
	}
	_ = sink
}

// 2. AccountBlock::compute_hash & Momentum::compute_hash
func BenchmarkAccountBlockComputeHash(b *testing.B) {
	ab := makeTestAccountBlock()
	var sink types.Hash
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = ab.ComputeHash()
	}
	_ = sink
}

func BenchmarkMomentumComputeHash0(b *testing.B) {
	m := makeTestMomentum(0)
	var sink types.Hash
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = m.ComputeHash()
	}
	_ = sink
}

func BenchmarkMomentumComputeHash10(b *testing.B) {
	m := makeTestMomentum(10)
	var sink types.Hash
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = m.ComputeHash()
	}
	_ = sink
}

// 3. Patch::dump + PatchHash (small 1 KB & dense 14 KB)
type kvOp struct {
	key []byte
	val []byte
	del bool
}

func makeTestPatchOps(entries int, valLen int) []kvOp {
	ops := make([]kvOp, entries)
	val := make([]byte, valLen)
	for i := range val {
		val[i] = byte(i*31 + 7)
	}
	for i := 0; i < entries; i++ {
		k := make([]byte, 34)
		k[0] = byte(i%9 + 1)
		binary.BigEndian.PutUint64(k[1:9], uint64(i)*0x9e3779b97f4a7c15)
		binary.BigEndian.PutUint64(k[9:17], uint64(i))
		if i%11 == 10 {
			ops[i] = kvOp{key: k, del: true}
		} else {
			v := make([]byte, valLen)
			copy(v, val)
			ops[i] = kvOp{key: k, val: v}
		}
	}
	return ops
}

func BenchmarkPatchBuildDump1KB(b *testing.B) {
	ops := makeTestPatchOps(10, 66)
	p0 := makeTestPatch(10, 66)
	b.ReportMetric(float64(len(p0.Dump())), "dump_bytes")
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		p := db.NewPatch()
		for _, op := range ops {
			if op.del {
				p.Delete(op.key)
			} else {
				p.Put(op.key, op.val)
			}
		}
		sink = p.Dump()
	}
	_ = sink
}

func BenchmarkPatchBuildHash1KB(b *testing.B) {
	ops := makeTestPatchOps(10, 66)
	var sink types.Hash
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		p := db.NewPatch()
		for _, op := range ops {
			if op.del {
				p.Delete(op.key)
			} else {
				p.Put(op.key, op.val)
			}
		}
		sink = db.PatchHash(p)
	}
	_ = sink
}

func BenchmarkPatchHashOnly1KB(b *testing.B) {
	p := makeTestPatch(10, 66)
	var sink types.Hash
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = db.PatchHash(p)
	}
	_ = sink
}

func BenchmarkPatchBuildDump14KB(b *testing.B) {
	ops := makeTestPatchOps(110, 100)
	p0 := makeTestPatch(110, 100)
	b.ReportMetric(float64(len(p0.Dump())), "dump_bytes")
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		p := db.NewPatch()
		for _, op := range ops {
			if op.del {
				p.Delete(op.key)
			} else {
				p.Put(op.key, op.val)
			}
		}
		sink = p.Dump()
	}
	_ = sink
}

func BenchmarkPatchBuildHash14KB(b *testing.B) {
	ops := makeTestPatchOps(110, 100)
	var sink types.Hash
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		p := db.NewPatch()
		for _, op := range ops {
			if op.del {
				p.Delete(op.key)
			} else {
				p.Put(op.key, op.val)
			}
		}
		sink = db.PatchHash(p)
	}
	_ = sink
}

func BenchmarkPatchHashOnly14KB(b *testing.B) {
	p := makeTestPatch(110, 100)
	var sink types.Hash
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = db.PatchHash(p)
	}
	_ = sink
}

// 4. Bech32 encode/decode & Base64 decode
func BenchmarkBech32Encode(b *testing.B) {
	addr := types.ParseAddressPanic("z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg")
	var sink string
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		sink = addr.String()
	}
	_ = sink
}

func BenchmarkBech32Decode(b *testing.B) {
	s := "z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg"
	var sink types.Address
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = types.ParseAddress(s)
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkBase64Decode64B(b *testing.B) {
	raw := make([]byte, 64)
	for i := range raw {
		raw[i] = byte(i * 7)
	}
	enc := base64.StdEncoding.EncodeToString(raw)
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = base64.StdEncoding.DecodeString(enc)
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

// 5. RLP encode/decode & Protobuf encode/decode
func BenchmarkRLPEncodeAccountBlock(b *testing.B) {
	ab := makeTestAccountBlock()
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = rlp.EncodeToBytes(ab)
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkRLPDecodeAccountBlock(b *testing.B) {
	ab := makeTestAccountBlock()
	raw, err := rlp.EncodeToBytes(ab)
	if err != nil {
		b.Fatal(err)
	}
	b.ReportMetric(float64(len(raw)), "rlp_bytes")
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var out nom.AccountBlock
		if err := rlp.DecodeBytes(raw, &out); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkRLPEncodeMomentum10(b *testing.B) {
	m := makeTestMomentum(10)
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = rlp.EncodeToBytes(m)
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkRLPDecodeMomentum10(b *testing.B) {
	m := makeTestMomentum(10)
	raw, err := rlp.EncodeToBytes(m)
	if err != nil {
		b.Fatal(err)
	}
	b.ReportMetric(float64(len(raw)), "rlp_bytes")
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var out nom.Momentum
		if err := rlp.DecodeBytes(raw, &out); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkProtoEncodeAccountBlock(b *testing.B) {
	ab := makeTestAccountBlock()
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = ab.Serialize()
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkProtoDecodeAccountBlock(b *testing.B) {
	ab := makeTestAccountBlock()
	raw, err := ab.Serialize()
	if err != nil {
		b.Fatal(err)
	}
	b.ReportMetric(float64(len(raw)), "proto_bytes")
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, err := nom.DeserializeAccountBlock(raw); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkProtoEncodeMomentum0(b *testing.B) {
	m := makeTestMomentum(0)
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = m.Serialize()
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkProtoDecodeMomentum0(b *testing.B) {
	m := makeTestMomentum(0)
	raw, err := m.Serialize()
	if err != nil {
		b.Fatal(err)
	}
	b.ReportMetric(float64(len(raw)), "proto_bytes")
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, err := nom.DeserializeMomentum(raw); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkProtoEncodeMomentum10(b *testing.B) {
	m := makeTestMomentum(10)
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = m.Serialize()
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkProtoDecodeMomentum10(b *testing.B) {
	m := makeTestMomentum(10)
	raw, err := m.Serialize()
	if err != nil {
		b.Fatal(err)
	}
	b.ReportMetric(float64(len(raw)), "proto_bytes")
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, err := nom.DeserializeMomentum(raw); err != nil {
			b.Fatal(err)
		}
	}
}

// 6. Ed25519 verify (Go stdlib cofactorless RFC 8032 `ed25519.Verify`)
func BenchmarkEd25519VerifyCold(b *testing.B) {
	ab := makeTestAccountBlock()
	msg := ab.Hash.Bytes()
	pub := ed25519.PublicKey(ab.PublicKey)
	sig := ab.Signature
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		ok, err := wallet.VerifySignature(pub, msg, sig)
		if err != nil || !ok {
			b.Fatal("verify failed")
		}
	}
}

// 7. ABI pack/unpack (Stake & Bridge)
func BenchmarkABIPackStake(b *testing.B) {
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = definition.ABIStake.PackMethod(definition.StakeMethodName, int64(2592000))
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkABIUnpackStake(b *testing.B) {
	data, err := definition.ABIStake.PackMethod(definition.StakeMethodName, int64(2592000))
	if err != nil {
		b.Fatal(err)
	}
	var out int64
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if err := definition.ABIStake.UnpackMethod(&out, definition.StakeMethodName, data); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkABIPackBridgeWrap(b *testing.B) {
	var sink []byte
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		var err error
		sink, err = definition.ABIBridge.PackMethod(definition.WrapTokenMethodName, uint32(2), uint32(1), "0x742d35Cc6634C0532925a3b844Bc454e4438f44e")
		if err != nil {
			b.Fatal(err)
		}
	}
	_ = sink
}

func BenchmarkABIUnpackBridgeWrap(b *testing.B) {
	data, err := definition.ABIBridge.PackMethod(definition.WrapTokenMethodName, uint32(2), uint32(1), "0x742d35Cc6634C0532925a3b844Bc454e4438f44e")
	if err != nil {
		b.Fatal(err)
	}
	type wrapParam struct {
		NetworkClass uint32
		ChainId      uint32
		ToAddress    string
	}
	var out wrapParam
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if err := definition.ABIBridge.UnpackMethod(&out, definition.WrapTokenMethodName, data); err != nil {
			b.Fatal(err)
		}
	}
}
