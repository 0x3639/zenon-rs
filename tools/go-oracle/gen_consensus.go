package main

import (
	"bytes"
	"fmt"
	"math/big"
	"math/rand"
	"sort"
	"time"

	"google.golang.org/protobuf/proto"

	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/consensus"
	cstorage "github.com/zenon-network/go-zenon/consensus/storage"
	"github.com/zenon-network/go-zenon/vm/constants"
)

type ConsensusVectors struct {
	Meta                 VectorMeta                    `json:"meta"`
	GoMathRandPerms      []GoRandPermVector            `json:"go_math_rand_perms"`
	ElectionSchedules    []ElectionScheduleVector      `json:"election_schedules"`
	Points               []ConsensusStoragePointVector `json:"points"`
	PointLeftAppends     []PointLeftAppendVector       `json:"point_left_appends"`
	PointDecodeEdgeCases []PointDecodeEdgeCase         `json:"point_decode_edge_cases"`
	ElectionDatas        []ElectionDataProtoVector     `json:"election_datas"`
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

type ElectionDataProtoVector struct {
	Name        string                 `json:"name"`
	Description string                 `json:"description"`
	Producers   []string               `json:"producers"`
	Delegations []ConsensusPillarInput `json:"delegations"`
	ProtoHex    string                 `json:"proto_hex"`
}

func deterministicPillarAddr(idx int) types.Address {
	h := types.NewHash([]byte(fmt.Sprintf("consensus-pillar-addr-%d", idx)))
	addr, err := types.BytesToAddress(h.Bytes()[:types.AddressSize])
	if err != nil {
		// Ensure valid user address prefix byte (0x00)
		raw := make([]byte, types.AddressSize)
		raw[0] = 0
		copy(raw[1:], h.Bytes()[:types.AddressSize-1])
		addr, err = types.BytesToAddress(raw)
		if err != nil {
			panic(err)
		}
	}
	return addr
}

func makeDelegations(count int) []*types.PillarDelegation {
	out := make([]*types.PillarDelegation, count)
	for i := 0; i < count; i++ {
		out[i] = &types.PillarDelegation{
			Name:      fmt.Sprintf("pillar_%02d", i),
			Producing: deterministicPillarAddr(i),
			Weight:    big.NewInt(int64(10000 - i*10)),
		}
	}
	return out
}

func cloneDelegations(in []*types.PillarDelegation) []*types.PillarDelegation {
	out := make([]*types.PillarDelegation, len(in))
	for i, d := range in {
		out[i] = &types.PillarDelegation{
			Name:      d.Name,
			Producing: d.Producing,
			Weight:    new(big.Int).Set(d.Weight),
		}
	}
	return out
}

func toPillarInputs(in []*types.PillarDelegation) []ConsensusPillarInput {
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

func sortedPointEntries(p *cstorage.Point) []ProducerDetailEntry {
	names := make([]string, 0, len(p.Pillars))
	for k := range p.Pillars {
		names = append(names, k)
	}
	sort.Strings(names)
	out := make([]ProducerDetailEntry, 0, len(names))
	for _, name := range names {
		d := p.Pillars[name]
		out = append(out, ProducerDetailEntry{
			Name:        name,
			ExpectedNum: d.ExpectedNum,
			FactualNum:  d.FactualNum,
			WeightDec:   d.Weight.String(),
		})
	}
	return out
}

func pointsEqual(a, b *cstorage.Point) bool {
	if a.PrevHash != b.PrevHash || a.EndHash != b.EndHash {
		return false
	}
	if a.TotalWeight.Cmp(b.TotalWeight) != 0 {
		return false
	}
	if len(a.Pillars) != len(b.Pillars) {
		return false
	}
	for k, va := range a.Pillars {
		vb, ok := b.Pillars[k]
		if !ok || va.ExpectedNum != vb.ExpectedNum || va.FactualNum != vb.FactualNum || va.Weight.Cmp(vb.Weight) != 0 {
			return false
		}
	}
	return true
}

func buildCanonicalPointProto(p *cstorage.Point) []byte {
	pb := &cstorage.ConsensusPointProto{
		EndHash:     p.EndHash.Bytes(),
		PrevHash:    p.PrevHash.Bytes(),
		TotalWeight: p.TotalWeight.Bytes(),
	}
	if len(p.Pillars) > 0 {
		names := make([]string, 0, len(p.Pillars))
		for k := range p.Pillars {
			names = append(names, k)
		}
		sort.Strings(names)
		pb.Content = make([]*cstorage.ProducerDetailProto, 0, len(names))
		for _, k := range names {
			v := p.Pillars[k]
			pb.Content = append(pb.Content, &cstorage.ProducerDetailProto{
				Name:        k,
				ExpectedNum: v.ExpectedNum,
				FactualNum:  v.FactualNum,
				Weight:      v.Weight.Bytes(),
			})
		}
	}
	raw, err := proto.Marshal(pb)
	if err != nil {
		panic(fmt.Sprintf("proto.Marshal ConsensusPointProto: %v", err))
	}
	return raw
}

func makePointVector(name, desc string, p *cstorage.Point) ConsensusStoragePointVector {
	// Always verify Go's live Point.Marshal() -> Point.Unmarshal() roundtrip produces identical decoded values.
	liveBytes, err := p.Marshal()
	if err != nil {
		panic(fmt.Sprintf("Point.Marshal %s: %v", name, err))
	}
	liveDec := &cstorage.Point{}
	if err := liveDec.Unmarshal(liveBytes); err != nil {
		panic(fmt.Sprintf("Point.Unmarshal live %s: %v", name, err))
	}
	if !pointsEqual(p, liveDec) {
		panic(fmt.Sprintf("Point live roundtrip mismatch for %s", name))
	}

	// Build canonical name-sorted proto (deterministic for any map size, per L5).
	canonicalBytes := buildCanonicalPointProto(p)
	canonDec := &cstorage.Point{}
	if err := canonDec.Unmarshal(canonicalBytes); err != nil {
		panic(fmt.Sprintf("Point.Unmarshal canonical %s: %v", name, err))
	}
	if !pointsEqual(p, canonDec) {
		panic(fmt.Sprintf("Point canonical roundtrip mismatch for %s", name))
	}

	exactOrder := len(p.Pillars) <= 1
	if exactOrder && !bytes.Equal(liveBytes, canonicalBytes) {
		panic(fmt.Sprintf("0/1-pillar Point.Marshal differed from canonical for %s", name))
	}

	return ConsensusStoragePointVector{
		Name:                    name,
		Description:             desc,
		PrevHash:                p.PrevHash.String(),
		EndHash:                 p.EndHash.String(),
		IsEmpty:                 p.IsEmpty(),
		TotalWeightDec:          p.TotalWeight.String(),
		PillarsSorted:           sortedPointEntries(p),
		CanonicalSortedProtoHex: toHex(canonicalBytes),
		ExactGoMarshalOrder:     exactOrder,
	}
}

func generateConsensus() *ConsensusVectors {
	savedConsensusConfig := constants.ConsensusConfig
	defer func() {
		constants.ConsensusConfig = savedConsensusConfig
	}()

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
		r := rand.New(rand.NewSource(ps.seed))
		out.GoMathRandPerms = append(out.GoMathRandPerms, GoRandPermVector{
			Seed: ps.seed,
			N:    ps.n,
			Perm: r.Perm(ps.n),
		})
	}

	// 2. ElectionAlgorithm.SelectProducers golden vectors
	runElection := func(name, desc string, nodeCount, randCount uint8, height uint64, delegations []*types.PillarDelegation) {
		constants.ConsensusConfig = &constants.Consensus{
			BlockTime:   10,
			NodeCount:   nodeCount,
			RandCount:   randCount,
			CountingZTS: types.ZnnTokenStandard,
		}
		cg := consensus.NewConsensusContext(time.Unix(1000000000, 0).UTC())
		ag := consensus.NewElectionAlgorithm(cg)

		// Snapshot inputs BEFORE SelectProducers (filterByWeight sorts context.delegations in place!).
		inputSnap := toPillarInputs(delegations)
		proofHash := types.NewHash([]byte(fmt.Sprintf("proof-momentum-%s-%d", name, height)))
		hh := &types.HashHeight{Hash: proofHash, Height: height}

		producers, err := ag.SelectProducers(consensus.NewAlgorithmContext(cloneDelegations(delegations), hh))
		var prodSnap []ConsensusPillarInput
		if err == nil {
			if len(producers) != int(nodeCount) {
				panic(fmt.Sprintf("election %s: expected %d producers, got %d", name, nodeCount, len(producers)))
			}
			prodSnap = toPillarInputs(producers)
		} else {
			prodSnap = make([]ConsensusPillarInput, 0)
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
	tiedUnsorted := []*types.PillarDelegation{
		{Name: "zeta", Producing: deterministicPillarAddr(100), Weight: big.NewInt(5000)},
		{Name: "alpha", Producing: deterministicPillarAddr(101), Weight: big.NewInt(5000)},
		{Name: "mid_b", Producing: deterministicPillarAddr(102), Weight: big.NewInt(5000)},
		{Name: "top_1", Producing: deterministicPillarAddr(103), Weight: big.NewInt(9000)},
		{Name: "beta", Producing: deterministicPillarAddr(104), Weight: big.NewInt(5000)},
		{Name: "low_z", Producing: deterministicPillarAddr(105), Weight: big.NewInt(1000)},
		{Name: "low_a", Producing: deterministicPillarAddr(106), Weight: big.NewInt(1000)},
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

	emptyPt := cstorage.NewEmptyPoint(h0)
	out.Points = append(out.Points, makePointVector(
		"empty_point",
		"NewEmptyPoint(h0): PrevHash == EndHash == h0, TotalWeight = 0, no pillars",
		emptyPt,
	))

	singlePt := &cstorage.Point{
		PrevHash:    h0,
		EndHash:     h1,
		TotalWeight: big.NewInt(2100000000000),
		Pillars: map[string]*cstorage.ProducerDetail{
			"TEST-pillar-1": {
				ExpectedNum: 10,
				FactualNum:  9,
				Weight:      big.NewInt(2100000000000),
			},
		},
	}
	out.Points = append(out.Points, makePointVector(
		"single_pillar_point",
		"Point with 1 pillar (exact Go Marshal order matches canonical sorted proto)",
		singlePt,
	))

	largeWeight := new(big.Int).Mul(big.NewInt(1_000_000_000_000), big.NewInt(100_000_000)) // 10^20 (> u64::MAX)
	multiPtA := &cstorage.Point{
		PrevHash:    h0,
		EndHash:     h1,
		TotalWeight: new(big.Int).Add(largeWeight, big.NewInt(500000000000)),
		Pillars: map[string]*cstorage.ProducerDetail{
			"pillar_alpha": {ExpectedNum: 15, FactualNum: 15, Weight: new(big.Int).Set(largeWeight)},
			"pillar_beta":  {ExpectedNum: 10, FactualNum: 8, Weight: big.NewInt(500000000000)},
			"pillar_zero":  {ExpectedNum: 5, FactualNum: 0, Weight: big.NewInt(0)},
		},
	}
	out.Points = append(out.Points, makePointVector(
		"multi_pillar_point_large_weight",
		"Point with 3 pillars including >u64 weight (10^20) and 0 weight; compare decoded structs per L5",
		multiPtA,
	))

	// 4. Point.LeftAppend vectors (valid merge + mismatched hash error)
	rightPt := &cstorage.Point{
		PrevHash:    h1,
		EndHash:     h2,
		TotalWeight: big.NewInt(7000),
		Pillars: map[string]*cstorage.ProducerDetail{
			"pillar_alpha": {ExpectedNum: 10, FactualNum: 9, Weight: big.NewInt(4000)},
			"pillar_gamma": {ExpectedNum: 5, FactualNum: 5, Weight: big.NewInt(3000)},
		},
	}
	leftPt := &cstorage.Point{
		PrevHash:    h0,
		EndHash:     h1,
		TotalWeight: big.NewInt(6000),
		Pillars: map[string]*cstorage.ProducerDetail{
			"pillar_alpha": {ExpectedNum: 10, FactualNum: 10, Weight: big.NewInt(4500)},
			"pillar_beta":  {ExpectedNum: 5, FactualNum: 4, Weight: big.NewInt(1500)},
		},
	}
	rightVec := makePointVector("right_h1_to_h2", "Right range (h1, h2]", rightPt)
	leftVec := makePointVector("left_h0_to_h1", "Left range (h0, h1]", leftPt)

	mergedPt := &cstorage.Point{
		PrevHash:    rightPt.PrevHash,
		EndHash:     rightPt.EndHash,
		TotalWeight: new(big.Int).Set(rightPt.TotalWeight),
		Pillars: map[string]*cstorage.ProducerDetail{
			"pillar_alpha": rightPt.Pillars["pillar_alpha"].Copy(),
			"pillar_gamma": rightPt.Pillars["pillar_gamma"].Copy(),
		},
	}
	if err := mergedPt.LeftAppend(leftPt); err != nil {
		panic(fmt.Sprintf("LeftAppend valid failed: %v", err))
	}
	mergedVec := makePointVector("merged_h0_to_h2", "Merged range (h0, h2] with overlapping pillar_alpha summed and disjoint pillar_beta copied", mergedPt)
	out.PointLeftAppends = append(out.PointLeftAppends, PointLeftAppendVector{
		Name:        "valid_left_append_overlap_and_disjoint",
		Description: "LeftAppend merges (h0, h1] into (h1, h2], summing TotalWeight and overlapping pillar_alpha while copying disjoint pillar_beta",
		Right:       rightVec,
		Left:        leftVec,
		Merged:      &mergedVec,
	})

	// Hash mismatch LeftAppend error
	badLeft := &cstorage.Point{
		PrevHash:    h0,
		EndHash:     h3, // != rightPt.PrevHash (h1)
		TotalWeight: big.NewInt(100),
		Pillars:     map[string]*cstorage.ProducerDetail{},
	}
	badLeftVec := makePointVector("bad_left_h0_to_h3", "Discontiguous left range (h0, h3]", badLeft)
	mismatchErr := rightPt.LeftAppend(badLeft)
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
		pbAbsentHashes := &cstorage.ConsensusPointProto{
			TotalWeight: big.NewInt(12345).Bytes(),
			Content: []*cstorage.ProducerDetailProto{
				{Name: "p1", ExpectedNum: 3, FactualNum: 2, Weight: big.NewInt(12345).Bytes()},
			},
		}
		raw, err := proto.Marshal(pbAbsentHashes)
		if err != nil {
			panic(err)
		}
		recv := &cstorage.Point{PrevHash: h1, EndHash: h2}
		uErr := recv.Unmarshal(raw)
		if uErr != nil {
			panic(uErr)
		}
		out.PointDecodeEdgeCases = append(out.PointDecodeEdgeCases, PointDecodeEdgeCase{
			Name:            "absent_hashes_preserve_receiver",
			Description:     "Empty EndHash/PrevHash bytes in protobuf leave receiver's existing hashes untouched (point.go:105-115)",
			InitialPrevHash: h1.String(),
			InitialEndHash:  h2.String(),
			ProtoHex:        toHex(raw),
			DecodedPrevHash: recv.PrevHash.String(),
			DecodedEndHash:  recv.EndHash.String(),
			DecodedWeight:   recv.TotalWeight.String(),
			DecodedPillars:  sortedPointEntries(recv),
		})
	}
	{
		pbBadHashLen := &cstorage.ConsensusPointProto{
			EndHash: []byte{0x01, 0x02, 0x03}, // invalid length != 32
		}
		raw, err := proto.Marshal(pbBadHashLen)
		if err != nil {
			panic(err)
		}
		recv := &cstorage.Point{}
		uErr := recv.Unmarshal(raw)
		if uErr == nil {
			panic("expected Point.Unmarshal error on 3-byte EndHash")
		}
		out.PointDecodeEdgeCases = append(out.PointDecodeEdgeCases, PointDecodeEdgeCase{
			Name:            "invalid_end_hash_length",
			Description:     "Non-empty EndHash with length != 32 fails Point.Unmarshal",
			InitialPrevHash: types.ZeroHash.String(),
			InitialEndHash:  types.ZeroHash.String(),
			ProtoHex:        toHex(raw),
			Error:           errStr(uErr),
			DecodedPrevHash: recv.PrevHash.String(),
			DecodedEndHash:  recv.EndHash.String(),
			DecodedWeight:   "0",
			DecodedPillars:  make([]ProducerDetailEntry, 0),
		})
	}

	// 6. ElectionData protobuf vectors (100% deterministic slice encoding)
	edCases := []struct {
		name string
		desc string
		ed   *cstorage.ElectionData
	}{
		{
			name: "empty_election_data",
			desc: "Empty Producers and Delegations slices",
			ed:   cstorage.GenElectionData([]types.Address{}, []*types.PillarDelegation{}),
		},
		{
			name: "single_producer_zero_weight",
			desc: "Single pillar delegation with Weight=0 (empty big-endian bytes)",
			ed: cstorage.GenElectionData(
				[]types.Address{deterministicPillarAddr(0)},
				[]*types.PillarDelegation{
					{Name: "zero_pillar", Producing: deterministicPillarAddr(0), Weight: big.NewInt(0)},
				},
			),
		},
		{
			name: "multi_producer_large_weights",
			desc: "5 producer slots backed by 3 delegations including >u64 weight (10^20)",
			ed: cstorage.GenElectionData(
				[]types.Address{
					deterministicPillarAddr(0),
					deterministicPillarAddr(1),
					deterministicPillarAddr(2),
					deterministicPillarAddr(0),
					deterministicPillarAddr(1),
				},
				[]*types.PillarDelegation{
					{Name: "TEST-pillar-1", Producing: deterministicPillarAddr(0), Weight: new(big.Int).Set(largeWeight)},
					{Name: "TEST-pillar-cool", Producing: deterministicPillarAddr(1), Weight: big.NewInt(200000000000)},
					{Name: "TEST-pillar-znn", Producing: deterministicPillarAddr(2), Weight: big.NewInt(150000000000)},
				},
			),
		},
	}
	for _, edc := range edCases {
		raw, err := edc.ed.Marshal()
		if err != nil {
			panic(fmt.Sprintf("ElectionData.Marshal %s: %v", edc.name, err))
		}
		dec := &cstorage.ElectionData{}
		if err := dec.Unmarshal(raw); err != nil {
			panic(fmt.Sprintf("ElectionData.Unmarshal %s: %v", edc.name, err))
		}
		reenc, err := dec.Marshal()
		if err != nil || !bytes.Equal(raw, reenc) {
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
