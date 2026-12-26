package main

import (
	"bytes"
	"fmt"
	"math/big"
	"sort"

	"github.com/0x3639/go-zenon-v1/internal/codec/proto"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/consensus/election"
	"github.com/0x3639/go-zenon-v1/internal/consensus/gorand"
	"github.com/0x3639/go-zenon-v1/internal/consensus/points"
	"github.com/0x3639/go-zenon-v1/internal/types"
)

type ConsensusVectors struct {
	Meta                 VectorMeta                    `json:"meta"`
	GoMathRandPerms      []GoRandPermVector            `json:"go_math_rand_perms"`
	ElectionSchedules    []ElectionScheduleVector      `json:"election_schedules"`
	Points               []ConsensusStoragePointVector `json:"points"`
	PointLeftAppends     []PointLeftAppendVector       `json:"point_left_appends"`
	PointDecodeEdgeCases []PointDecodeEdgeCase         `json:"point_decode_edge_cases"`
	ElectionDatas        []ElectionDataProtoVector     `json:"election_datas"`
	ElectionDecodeCases  []ElectionDecodeCase          `json:"election_decode_cases"`
}

type GoRandPermVector struct {
	Seed int64 `json:"seed"`
	N    int   `json:"n"`
	Perm []int `json:"perm"`
}

type ConsensusPillarInput struct {
	Name      string `json:"name"`
	Producing string `json:"producing"`
	WeightDec string `json:"weight_dec"`
}

type ElectionScheduleVector struct {
	Name        string                 `json:"name"`
	Description string                 `json:"description"`
	NodeCount   uint8                  `json:"node_count"`
	RandCount   uint8                  `json:"rand_count"`
	ProofHeight uint64                 `json:"proof_height"`
	ProofHash   string                 `json:"proof_hash"`
	Delegations []ConsensusPillarInput `json:"delegations"`
	Error       *string                `json:"error,omitempty"`
	Producers   []ConsensusPillarInput `json:"producers"`
}

type ProducerDetailEntry struct {
	Name        string `json:"name"`
	ExpectedNum uint32 `json:"expected_num"`
	FactualNum  uint32 `json:"factual_num"`
	WeightDec   string `json:"weight_dec"`
}

type ConsensusStoragePointVector struct {
	Name                    string                `json:"name"`
	Description             string                `json:"description"`
	PrevHash                string                `json:"prev_hash"`
	EndHash                 string                `json:"end_hash"`
	IsEmpty                 bool                  `json:"is_empty"`
	TotalWeightDec          string                `json:"total_weight_dec"`
	PillarsSorted           []ProducerDetailEntry `json:"pillars_sorted"`
	CanonicalSortedProtoHex string                `json:"canonical_sorted_proto_hex"`
	ExactGoMarshalOrder     bool                  `json:"exact_go_marshal_order"`
}

type PointLeftAppendVector struct {
	Name        string                       `json:"name"`
	Description string                       `json:"description"`
	Right       ConsensusStoragePointVector  `json:"right"`
	Left        ConsensusStoragePointVector  `json:"left"`
	Error       *string                      `json:"error,omitempty"`
	Merged      *ConsensusStoragePointVector `json:"merged,omitempty"`
}

type PointDecodeEdgeCase struct {
	Name            string                `json:"name"`
	Description     string                `json:"description"`
	InitialPrevHash string                `json:"initial_prev_hash"`
	InitialEndHash  string                `json:"initial_end_hash"`
	ProtoHex        string                `json:"proto_hex"`
	Error           *string               `json:"error,omitempty"`
	DecodedPrevHash string                `json:"decoded_prev_hash"`
	DecodedEndHash  string                `json:"decoded_end_hash"`
	DecodedWeight   string                `json:"decoded_total_weight_dec"`
	DecodedPillars  []ProducerDetailEntry `json:"decoded_pillars_sorted"`
}

// ElectionDecodeCase is one ElectionData wire text: refused with Error, or read and written back.
type ElectionDecodeCase struct {
	Name         string  `json:"name"`
	ProtoHex     string  `json:"proto_hex"`
	ReencodedHex string  `json:"reencoded_hex"`
	Error        *string `json:"error,omitempty"`
}

type ElectionDataProtoVector struct {
	Name        string                 `json:"name"`
	Description string                 `json:"description"`
	Producers   []string               `json:"producers"`
	Delegations []ConsensusPillarInput `json:"delegations"`
	ProtoHex    string                 `json:"proto_hex"`
}

func deterministicPillarAddr(idx int) types.Address {
	h := types.NewHash([]byte(fmt.Sprintf("consensus-pillar-addr-%d", idx)))
	addr, err := types.BytesToAddress(h[:types.AddressSize])
	if err != nil {
		// Ensure valid user address prefix byte (0x00)
		raw := make([]byte, types.AddressSize)
		raw[0] = 0
		copy(raw[1:], h[:types.AddressSize-1])
		addr, err = types.BytesToAddress(raw)
		if err != nil {
			panic(err)
		}
	}
	return addr
}

func makeDelegations(count int) []types.PillarDelegation {
	out := make([]types.PillarDelegation, count)
	for i := 0; i < count; i++ {
		out[i] = types.PillarDelegation{
			Name:      fmt.Sprintf("pillar_%02d", i),
			Producing: deterministicPillarAddr(i),
			Weight:    common.FromUint64(uint64(10000 - i*10)),
		}
	}
	return out
}

func toPillarInputs(in []types.PillarDelegation) []ConsensusPillarInput {
	out := make([]ConsensusPillarInput, len(in))
	for i, d := range in {
		out[i] = ConsensusPillarInput{
			Name:      d.Name,
			Producing: d.Producing.String(),
			WeightDec: d.Weight.String(),
		}
	}
	return out
}

func sortedPointEntries(p *points.ConsensusPoint) []ProducerDetailEntry {
	names := make([]string, 0, len(p.Content))
	for k := range p.Content {
		names = append(names, k)
	}
	sort.Strings(names)
	out := make([]ProducerDetailEntry, 0, len(names))
	for _, name := range names {
		d := p.Content[name]
		out = append(out, ProducerDetailEntry{
			Name:        name,
			ExpectedNum: d.ExpectedNum,
			FactualNum:  d.FactualNum,
			WeightDec:   d.Weight.String(),
		})
	}
	return out
}

func pointsEqual(a, b *points.ConsensusPoint) bool {
	if a.PrevHash != b.PrevHash || a.EndHash != b.EndHash {
		return false
	}
	if a.TotalWeight != b.TotalWeight {
		return false
	}
	if len(a.Content) != len(b.Content) {
		return false
	}
	for k, va := range a.Content {
		vb, ok := b.Content[k]
		if !ok || va.ExpectedNum != vb.ExpectedNum || va.FactualNum != vb.FactualNum || va.Weight != vb.Weight {
			return false
		}
	}
	return true
}

func makePointVector(name, desc string, p *points.ConsensusPoint) ConsensusStoragePointVector {
	// v1 always writes the pillars sorted by name, so its live encoding is the canonical one.
	canonicalBytes := points.EncodeConsensusPointProto(p)
	if !pointsEqual(p, must(points.DecodeConsensusPointProto(canonicalBytes))) {
		panic(fmt.Sprintf("Point roundtrip mismatch for %s", name))
	}

	return ConsensusStoragePointVector{
		Name:                    name,
		Description:             desc,
		PrevHash:                p.PrevHash.String(),
		EndHash:                 p.EndHash.String(),
		IsEmpty:                 p.PrevHash == p.EndHash,
		TotalWeightDec:          p.TotalWeight.String(),
		PillarsSorted:           sortedPointEntries(p),
		CanonicalSortedProtoHex: toHex(canonicalBytes),
		ExactGoMarshalOrder:     true,
	}
}

func generateConsensus() *ConsensusVectors {
	out := &ConsensusVectors{
		Meta: makeMeta("consensus"),
	}

	// 1. Go math/rand v1 Perm(n) vectors (so Rust zenon-consensus can verify its LFSR RNG directly)
	permSpecs := []struct {
		seed int64
		n    int
	}{
		{0, 1},
		{0, 5},
		{1, 3},
		{1, 5},
		{2, 3},
		{2, 5},
		{42, 15},
		{42, 30},
		{43, 35},
		{100, 10},
		{999999, 30},
		{1000000, 35},
	}
	for _, ps := range permSpecs {
		out.GoMathRandPerms = append(out.GoMathRandPerms, GoRandPermVector{
			Seed: ps.seed,
			N:    ps.n,
			Perm: gorand.NewGoRand(ps.seed).Perm(ps.n),
		})
	}

	// 2. ElectionAlgorithm.SelectProducers golden vectors
	runElection := func(name, desc string, nodeCount, randCount uint8, height uint64, delegations []types.PillarDelegation) {
		inputSnap := toPillarInputs(delegations)
		proofHash := types.NewHash([]byte(fmt.Sprintf("proof-momentum-%s-%d", name, height)))

		producers, sorted, err := election.SelectProducers(delegations, height, int(nodeCount), int(randCount))
		prodSnap := make([]ConsensusPillarInput, 0)
		if err == nil {
			if len(producers) != int(nodeCount) {
				panic(fmt.Sprintf("election %s: expected %d producers, got %d", name, nodeCount, len(producers)))
			}
			// v1 returns addresses only; the pillar comes back through its unique address.
			byAddress := make(map[types.Address]types.PillarDelegation, len(sorted))
			for _, d := range sorted {
				byAddress[d.Producing] = d
			}
			for _, addr := range producers {
				prodSnap = append(prodSnap, toPillarInputs([]types.PillarDelegation{byAddress[addr]})...)
			}
		}

		out.ElectionSchedules = append(out.ElectionSchedules, ElectionScheduleVector{
			Name:        name,
			Description: desc,
			NodeCount:   nodeCount,
			RandCount:   randCount,
			ProofHeight: height,
			ProofHash:   proofHash.String(),
			Delegations: inputSnap,
			Error:       errStr(err),
			Producers:   prodSnap,
		})
	}

	// Empty delegations -> ErrNoActivePillars
	runElection("empty_delegations_small", "Empty active pillar set returns ErrNoActivePillars", 5, 2, 1, nil)
	runElection("empty_delegations_alphanet", "Alphanet 30/15 with empty delegations returns ErrNoActivePillars", 30, 15, 42, nil)

	// Small config (NodeCount=5, RandCount=2): < NodeCount, == NodeCount, > NodeCount, multiple seeds
	runElection("small_1_pillar_h0", "1 pillar < NodeCount=5: fills all 5 slots with pillar_00", 5, 2, 0, makeDelegations(1))
	runElection("small_2_pillars_h1", "2 pillars < NodeCount=5: wrap-fill via Perm(2) then shuffle", 5, 2, 1, makeDelegations(2))
	runElection("small_3_pillars_h1", "3 pillars < NodeCount=5 at height 1", 5, 2, 1, makeDelegations(3))
	runElection("small_3_pillars_h2", "3 pillars < NodeCount=5 at height 2 (different seed)", 5, 2, 2, makeDelegations(3))
	runElection("small_5_pillars_h100", "5 pillars == NodeCount=5: top 3 + random 2 from remainder, then shuffle", 5, 2, 100, makeDelegations(5))
	runElection("small_6_pillars_h100", "6 pillars > NodeCount=5: top 5 split into 3 kept + (2+1) groupB for 2 random draws", 5, 2, 100, makeDelegations(6))
	runElection("small_10_pillars_h999999", "10 pillars > NodeCount=5 at high height 999999", 5, 2, 999999, makeDelegations(10))

	// Tied weights + unsorted input order (tests SortPDByWeight tie-breaking: descending weight, ascending name)
	tiedUnsorted := []types.PillarDelegation{
		{Name: "zeta", Producing: deterministicPillarAddr(100), Weight: common.FromUint64(5000)},
		{Name: "alpha", Producing: deterministicPillarAddr(101), Weight: common.FromUint64(5000)},
		{Name: "mid_b", Producing: deterministicPillarAddr(102), Weight: common.FromUint64(5000)},
		{Name: "top_1", Producing: deterministicPillarAddr(103), Weight: common.FromUint64(9000)},
		{Name: "beta", Producing: deterministicPillarAddr(104), Weight: common.FromUint64(5000)},
		{Name: "low_z", Producing: deterministicPillarAddr(105), Weight: common.FromUint64(1000)},
		{Name: "low_a", Producing: deterministicPillarAddr(106), Weight: common.FromUint64(1000)},
	}
	runElection("small_tied_weights_unsorted_h7", "Unsorted delegations with tied weights (5000 & 1000) verify descending-weight, ascending-name tiebreak", 5, 2, 7, tiedUnsorted)

	// Alphanet config (NodeCount=30, RandCount=15)
	runElection("alphanet_3_pillars_h1", "Alphanet 30/15 with 3 pillars (mock genesis count) at height 1", 30, 15, 1, makeDelegations(3))
	runElection("alphanet_30_pillars_h42", "Alphanet 30/15 with exactly 30 pillars at height 42", 30, 15, 42, makeDelegations(30))
	runElection("alphanet_31_pillars_h42", "Alphanet 30/15 with 31 pillars (1 spill-over into groupB) at height 42", 30, 15, 42, makeDelegations(31))
	runElection("alphanet_50_pillars_h1000000", "Alphanet 30/15 with 50 pillars at height 1,000,000", 30, 15, 1000000, makeDelegations(50))

	// 3. Consensus storage Point vectors
	h0 := types.NewHash([]byte("point-hash-0"))
	h1 := types.NewHash([]byte("point-hash-1"))
	h2 := types.NewHash([]byte("point-hash-2"))
	h3 := types.NewHash([]byte("point-hash-3"))

	emptyPt := &points.ConsensusPoint{PrevHash: h0, EndHash: h0, Content: map[string]*points.ProducerDetail{}}
	out.Points = append(out.Points, makePointVector(
		"empty_point",
		"NewEmptyPoint(h0): PrevHash == EndHash == h0, TotalWeight = 0, no pillars",
		emptyPt,
	))

	singlePt := &points.ConsensusPoint{
		PrevHash:    h0,
		EndHash:     h1,
		TotalWeight: common.FromUint64(2100000000000),
		Content: map[string]*points.ProducerDetail{
			"TEST-pillar-1": {
				ExpectedNum: 10,
				FactualNum:  9,
				Weight:      common.FromUint64(2100000000000),
			},
		},
	}
	out.Points = append(out.Points, makePointVector(
		"single_pillar_point",
		"Point with 1 pillar (exact Go Marshal order matches canonical sorted proto)",
		singlePt,
	))

	largeWeight := new(big.Int).Mul(big.NewInt(1_000_000_000_000), big.NewInt(100_000_000)) // 10^20 (> u64::MAX)
	multiPtA := &points.ConsensusPoint{
		PrevHash:    h0,
		EndHash:     h1,
		TotalWeight: bigToU256(new(big.Int).Add(largeWeight, big.NewInt(500000000000))),
		Content: map[string]*points.ProducerDetail{
			"pillar_alpha": {ExpectedNum: 15, FactualNum: 15, Weight: bigToU256(largeWeight)},
			"pillar_beta":  {ExpectedNum: 10, FactualNum: 8, Weight: common.FromUint64(500000000000)},
			"pillar_zero":  {ExpectedNum: 5, FactualNum: 0, Weight: common.FromUint64(0)},
		},
	}
	out.Points = append(out.Points, makePointVector(
		"multi_pillar_point_large_weight",
		"Point with 3 pillars including >u64 weight (10^20) and 0 weight; compare decoded structs per L5",
		multiPtA,
	))

	// 4. Point.LeftAppend vectors (valid merge + mismatched hash error)
	rightPt := &points.ConsensusPoint{
		PrevHash:    h1,
		EndHash:     h2,
		TotalWeight: common.FromUint64(7000),
		Content: map[string]*points.ProducerDetail{
			"pillar_alpha": {ExpectedNum: 10, FactualNum: 9, Weight: common.FromUint64(4000)},
			"pillar_gamma": {ExpectedNum: 5, FactualNum: 5, Weight: common.FromUint64(3000)},
		},
	}
	leftPt := &points.ConsensusPoint{
		PrevHash:    h0,
		EndHash:     h1,
		TotalWeight: common.FromUint64(6000),
		Content: map[string]*points.ProducerDetail{
			"pillar_alpha": {ExpectedNum: 10, FactualNum: 10, Weight: common.FromUint64(4500)},
			"pillar_beta":  {ExpectedNum: 5, FactualNum: 4, Weight: common.FromUint64(1500)},
		},
	}
	rightVec := makePointVector("right_h1_to_h2", "Right range (h1, h2]", rightPt)
	leftVec := makePointVector("left_h0_to_h1", "Left range (h0, h1]", leftPt)

	mergedPt := must(points.LeftAppend(rightPt, leftPt))
	mergedVec := makePointVector("merged_h0_to_h2", "Merged range (h0, h2] with overlapping pillar_alpha summed and disjoint pillar_beta copied", mergedPt)
	out.PointLeftAppends = append(out.PointLeftAppends, PointLeftAppendVector{
		Name:        "valid_left_append_overlap_and_disjoint",
		Description: "LeftAppend merges (h0, h1] into (h1, h2], summing TotalWeight and overlapping pillar_alpha while copying disjoint pillar_beta",
		Right:       rightVec,
		Left:        leftVec,
		Merged:      &mergedVec,
	})

	// Hash mismatch LeftAppend error
	badLeft := &points.ConsensusPoint{
		PrevHash:    h0,
		EndHash:     h3, // != rightPt.PrevHash (h1)
		TotalWeight: common.FromUint64(100),
		Content:     map[string]*points.ProducerDetail{},
	}
	badLeftVec := makePointVector("bad_left_h0_to_h3", "Discontiguous left range (h0, h3]", badLeft)
	_, mismatchErr := points.LeftAppend(rightPt, badLeft)
	if mismatchErr == nil {
		panic("expected LeftAppend mismatch error")
	}
	out.PointLeftAppends = append(out.PointLeftAppends, PointLeftAppendVector{
		Name:        "mismatched_end_prev_hash_error",
		Description: "LeftAppend rejects left.EndHash != right.PrevHash",
		Right:       rightVec,
		Left:        badLeftVec,
		Error:       errStr(mismatchErr),
	})

	// 5. Point.Unmarshal edge cases (absent PrevHash/EndHash preserves receiver hashes; bad hash length errors)
	{
		// EndHash and PrevHash are absent. v1 decodes into a fresh point, so there is no
		// receiver whose hashes could survive: both come out zero.
		raw := proto.AppendTagBytes(nil, 3, []byte{0x30, 0x39})
		raw = proto.AppendTagBytes(raw, 4, points.EncodeProducerDetailProto(points.ProducerDetail{
			Name: "p1", ExpectedNum: 3, FactualNum: 2, Weight: common.FromUint64(12345),
		}))
		recv := must(points.DecodeConsensusPointProto(raw))
		out.PointDecodeEdgeCases = append(out.PointDecodeEdgeCases, PointDecodeEdgeCase{
			Name:            "absent_hashes_preserve_receiver",
			Description:     "Absent PrevHash and EndHash decode as zero hashes; go-zenon kept the receiver's hashes, hence the name and the initial values",
			InitialPrevHash: h1.String(),
			InitialEndHash:  h2.String(),
			ProtoHex:        toHex(raw),
			DecodedPrevHash: recv.PrevHash.String(),
			DecodedEndHash:  recv.EndHash.String(),
			DecodedWeight:   recv.TotalWeight.String(),
			DecodedPillars:  sortedPointEntries(recv),
		})
	}
	hash := bytes.Repeat([]byte{0x11}, types.HashSize)
	hugeWeight := bytes.Repeat([]byte{0x01}, 33)
	detail := func(raw []byte) []byte { return proto.AppendTagBytes(nil, 4, raw) }
	for _, pc := range []struct {
		name string
		desc string
		raw  []byte
	}{
		{"invalid_end_hash_length", "An EndHash with length != 32 is a corrupt point", proto.AppendTagBytes(nil, 2, []byte{0x01, 0x02, 0x03})},
		{"empty_prev_hash", "A PrevHash that is present must have 32 bytes", proto.AppendTagBytes(nil, 1, nil)},
		{"empty_end_hash", "An EndHash that is present must have 32 bytes", proto.AppendTagBytes(nil, 2, nil)},
		{"empty_then_valid_prev_hash", "Every occurrence of a field is checked", proto.AppendTagBytes(proto.AppendTagBytes(nil, 1, nil), 1, hash)},
		{"prev_hash_varint", "A known field with another wire type is corrupt", proto.AppendTagVarint(nil, 1, 5)},
		{"end_hash_fixed32", "A known field with another wire type is corrupt", proto.AppendTagFixed32(nil, 2, 5)},
		{"total_weight_varint", "A known field with another wire type is corrupt", proto.AppendTagVarint(nil, 3, 5)},
		{"content_varint", "A known field with another wire type is corrupt", proto.AppendTagVarint(nil, 4, 5)},
		{"producer_name_varint", "A known field with another wire type is corrupt", detail(proto.AppendTagVarint(nil, 1, 5))},
		{"factual_num_varint", "The counts are fixed32", detail(proto.AppendTagVarint(nil, 2, 5))},
		{"expected_num_bytes", "The counts are fixed32", detail(proto.AppendTagBytes(nil, 3, []byte{5, 0, 0, 0}))},
		{"producer_weight_varint", "A known field with another wire type is corrupt", detail(proto.AppendTagVarint(nil, 4, 5))},
		{"total_weight_33_bytes", "A weight has at most 32 bytes", proto.AppendTagBytes(nil, 3, hugeWeight)},
		{"total_weight_33_bytes_leading_zero", "A weight has at most 32 bytes, zeros included", proto.AppendTagBytes(nil, 3, make([]byte, 33))},
		{"producer_weight_33_bytes", "A weight has at most 32 bytes", detail(proto.AppendTagBytes(nil, 4, hugeWeight))},
		{"weights_of_32_bytes", "The largest weights are read", proto.AppendTagBytes(proto.AppendTagBytes(nil, 3, bytes.Repeat([]byte{0xff}, 32)), 4, proto.AppendTagBytes(proto.AppendTagString(nil, 1, "p1"), 4, bytes.Repeat([]byte{0xff}, 32)))},
		{"unknown_field_skipped", "An unknown field is skipped", proto.AppendTagBytes(proto.AppendTagVarint(nil, 9, 5), 3, []byte{0x2a})},
	} {
		c := PointDecodeEdgeCase{
			Name:            pc.name,
			Description:     pc.desc,
			InitialPrevHash: types.ZeroHash.String(),
			InitialEndHash:  types.ZeroHash.String(),
			ProtoHex:        toHex(pc.raw),
			DecodedPrevHash: types.ZeroHash.String(),
			DecodedEndHash:  types.ZeroHash.String(),
			DecodedWeight:   "0",
			DecodedPillars:  make([]ProducerDetailEntry, 0),
		}
		recv, uErr := points.DecodeConsensusPointProto(pc.raw)
		if c.Error = errStr(uErr); uErr == nil {
			c.DecodedPrevHash = recv.PrevHash.String()
			c.DecodedEndHash = recv.EndHash.String()
			c.DecodedWeight = recv.TotalWeight.String()
			c.DecodedPillars = sortedPointEntries(recv)
		}
		out.PointDecodeEdgeCases = append(out.PointDecodeEdgeCases, c)
	}

	// ElectionData that is refused, or read although it is not what the encoder writes.
	producer := deterministicPillarAddr(0).Bytes()
	delegation := func(raw []byte) []byte { return proto.AppendTagBytes(nil, 2, raw) }
	withProducer := proto.AppendTagBytes(nil, 1, producer)
	for _, ec := range []struct {
		name string
		raw  []byte
	}{
		{"producer_varint", proto.AppendTagVarint(nil, 1, 5)},
		{"producer_empty", proto.AppendTagBytes(nil, 1, nil)},
		{"producer_19_bytes", proto.AppendTagBytes(nil, 1, producer[:19])},
		{"delegation_varint", proto.AppendTagVarint(nil, 2, 5)},
		{"producing_address_varint", delegation(proto.AppendTagVarint(nil, 1, 5))},
		{"producing_address_missing", delegation(proto.AppendTagString(nil, 2, "p1"))},
		{"producing_address_empty", delegation(proto.AppendTagBytes(nil, 1, nil))},
		{"name_varint", delegation(proto.AppendTagVarint(bytes.Clone(withProducer), 2, 5))},
		{"weight_varint", delegation(proto.AppendTagVarint(bytes.Clone(withProducer), 3, 5))},
		{"weight_33_bytes", delegation(proto.AppendTagBytes(bytes.Clone(withProducer), 3, hugeWeight))},
		{"bad_delegation_before_bad_producer", proto.AppendTagVarint(delegation(nil), 1, 5)},
		{"weight_32_bytes", delegation(proto.AppendTagBytes(bytes.Clone(withProducer), 3, bytes.Repeat([]byte{0xff}, 32)))},
		{"unknown_field_skipped", proto.AppendTagVarint(proto.AppendTagVarint(nil, 9, 5), 9, 5)},
	} {
		c := ElectionDecodeCase{Name: ec.name, ProtoHex: toHex(ec.raw)}
		ed, uErr := election.DecodeElectionDataProto(ec.raw)
		if c.Error = errStr(uErr); uErr == nil {
			c.ReencodedHex = toHex(election.EncodeElectionDataProto(ed))
		}
		out.ElectionDecodeCases = append(out.ElectionDecodeCases, c)
	}

	// 6. ElectionData protobuf vectors (100% deterministic slice encoding)
	edCases := []struct {
		name string
		desc string
		ed   *election.ElectionData
	}{
		{
			name: "empty_election_data",
			desc: "Empty Producers and Delegations slices",
			ed: &election.ElectionData{
				Producers:   []types.Address{},
				Delegations: []types.PillarDelegation{},
			},
		},
		{
			name: "single_producer_zero_weight",
			desc: "Single pillar delegation with Weight=0 (empty big-endian bytes)",
			ed: &election.ElectionData{
				Producers: []types.Address{deterministicPillarAddr(0)},
				Delegations: []types.PillarDelegation{
					{Name: "zero_pillar", Producing: deterministicPillarAddr(0), Weight: common.FromUint64(0)},
				},
			},
		},
		{
			name: "multi_producer_large_weights",
			desc: "5 producer slots backed by 3 delegations including >u64 weight (10^20)",
			ed: &election.ElectionData{
				Producers: []types.Address{
					deterministicPillarAddr(0),
					deterministicPillarAddr(1),
					deterministicPillarAddr(2),
					deterministicPillarAddr(0),
					deterministicPillarAddr(1),
				},
				Delegations: []types.PillarDelegation{
					{Name: "TEST-pillar-1", Producing: deterministicPillarAddr(0), Weight: bigToU256(largeWeight)},
					{Name: "TEST-pillar-cool", Producing: deterministicPillarAddr(1), Weight: common.FromUint64(200000000000)},
					{Name: "TEST-pillar-znn", Producing: deterministicPillarAddr(2), Weight: common.FromUint64(150000000000)},
				},
			},
		},
	}
	for _, edc := range edCases {
		raw := election.EncodeElectionDataProto(edc.ed)
		dec := must(election.DecodeElectionDataProto(raw))
		if !bytes.Equal(raw, election.EncodeElectionDataProto(dec)) {
			panic(fmt.Sprintf("ElectionData roundtrip mismatch for %s", edc.name))
		}
		prods := make([]string, len(edc.ed.Producers))
		for i, a := range edc.ed.Producers {
			prods[i] = a.String()
		}
		out.ElectionDatas = append(out.ElectionDatas, ElectionDataProtoVector{
			Name:        edc.name,
			Description: edc.desc,
			Producers:   prods,
			Delegations: toPillarInputs(edc.ed.Delegations),
			ProtoHex:    toHex(raw),
		})
	}

	return out
}
