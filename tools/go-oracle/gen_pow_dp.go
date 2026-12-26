package main

import (
	"encoding/binary"
	"fmt"
	"math"
	"math/big"

	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/pillar"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
)

type PowDPVectors struct {
	Meta                   VectorMeta                `json:"meta"`
	Constants              PowDPConstants            `json:"constants"`
	PoWThresholds          []PoWThresholdVector      `json:"pow_thresholds"`
	PoWNonceChecks         []PoWNonceCheckVector     `json:"pow_nonce_checks"`
	DifficultyConversions  []DifficultyConvVector    `json:"difficulty_conversions"`
	RequiredPlasmaToDiff   []PlasmaToDiffVector      `json:"required_plasma_to_difficulty"`
	FusedAmountConversions []FusedAmountConvVector   `json:"fused_amount_conversions"`
	DynamicPriceSteps      []DynamicPriceStepVector  `json:"dynamic_price_steps"`
	DynamicPriceTrajectory []PriceTrajectoryPoint    `json:"dynamic_price_trajectory"`
	ComputeBasePlasmaCases []ComputeBasePlasmaVector `json:"compute_base_plasma_cases"`
	ValidPriceCases        []ValidPriceVector        `json:"valid_price_cases"`
	HigherPriceCases       []HigherPriceVector       `json:"higher_price_cases"`
	BlockBasePlasmaCases   []BlockBasePlasmaVector   `json:"block_base_plasma_cases"`
	PriceLimits            PriceLimitVectors         `json:"price_limits"`
}

type PowDPConstants struct {
	AccountBlockBasePlasma        uint64 `json:"account_block_base_plasma"`
	ABByteDataPlasma              uint64 `json:"ab_byte_data_plasma"`
	EmbeddedSimplePlasma          uint64 `json:"embedded_simple_plasma"`
	EmbeddedWResponse             uint64 `json:"embedded_w_response"`
	EmbeddedWDoubleResponse       uint64 `json:"embedded_w_double_response"`
	PlasmaPerFusionUnit           uint64 `json:"plasma_per_fusion_unit"`
	CostPerFusionUnit             uint64 `json:"cost_per_fusion_unit"`
	PoWDifficultyPerPlasma        uint64 `json:"pow_difficulty_per_plasma"`
	MaxDataLength                 uint64 `json:"max_data_length"`
	PreDPMaxFusionUnits           uint64 `json:"pre_dp_max_fusion_units"`
	PreDPMaxFusionPlasma          uint64 `json:"pre_dp_max_fusion_plasma"`
	PreDPMaxFusedAmount           uint64 `json:"pre_dp_max_fused_amount"`
	PreDPMaxPoWPlasma             uint64 `json:"pre_dp_max_pow_plasma"`
	PreDPMaxDifficulty            uint64 `json:"pre_dp_max_difficulty"`
	PostDPMaxFusionUnits          uint64 `json:"post_dp_max_fusion_units"`
	PostDPMaxFusionPlasma         uint64 `json:"post_dp_max_fusion_plasma"`
	PostDPMaxFusedAmount          uint64 `json:"post_dp_max_fused_amount"`
	PostDPMaxPoWPlasma            uint64 `json:"post_dp_max_pow_plasma"`
	PostDPMaxDifficulty           uint64 `json:"post_dp_max_difficulty"`
	MinResourcePrice              uint64 `json:"min_resource_price"`
	PriceScaleFactor              uint64 `json:"price_scale_factor"`
	DefaultMaxBasePlasmaInMom     uint64 `json:"default_max_base_plasma_in_momentum"`
	DefaultFusedPlasmaTarget      uint64 `json:"default_fused_plasma_target"`
	DefaultPowPlasmaTarget        uint64 `json:"default_pow_plasma_target"`
	DefaultMaxPriceChangePercent  uint8  `json:"default_max_price_change_percent"`
	DefaultPriceChangeDenominator uint8  `json:"default_price_change_denominator"`
	DefaultMaxContractBlocks      uint64 `json:"default_max_contract_blocks"`
}

type PoWThresholdVector struct {
	Name               string `json:"name"`
	Difficulty         uint64 `json:"difficulty"`
	PostDPThresholdU64 uint64 `json:"post_dp_threshold_u64"`
	PostDPTargetLEHex  string `json:"post_dp_target_le_hex"`
	LegacyThresholdU64 uint64 `json:"legacy_threshold_u64"`
	LegacyTargetLEHex  string `json:"legacy_target_le_hex"`
	DivergesPreVsPost  bool   `json:"diverges_pre_vs_post"`
}

type PoWNonceCheckVector struct {
	Name                string `json:"name"`
	Address             string `json:"address"`
	PreviousHash        string `json:"previous_hash"`
	DataHashHex         string `json:"data_hash_hex"`
	Difficulty          uint64 `json:"difficulty"`
	NonceHex            string `json:"nonce_hex"`
	DigestFirst8Hex     string `json:"digest_first8_hex"`
	DigestLEU64         uint64 `json:"digest_le_u64"`
	CheckPoWNonce       bool   `json:"check_pow_nonce"`
	CheckPoWNonceLegacy bool   `json:"check_pow_nonce_legacy"`
}

type DifficultyConvVector struct {
	Name         string `json:"name"`
	Difficulty   uint64 `json:"difficulty"`
	PreDPPlasma  uint64 `json:"pre_dp_plasma"`
	PostDPPlasma uint64 `json:"post_dp_plasma"`
}

type PlasmaToDiffVector struct {
	Name           string  `json:"name"`
	RequiredPlasma uint64  `json:"required_plasma"`
	PreDPDiff      uint64  `json:"pre_dp_difficulty"`
	PreDPErr       *string `json:"pre_dp_error,omitempty"`
	PostDPDiff     uint64  `json:"post_dp_difficulty"`
	PostDPErr      *string `json:"post_dp_error,omitempty"`
}

type FusedAmountConvVector struct {
	Name         string `json:"name"`
	AmountDec    string `json:"amount_dec"`
	AmountIsNil  bool   `json:"amount_is_nil"`
	PreDPPlasma  uint64 `json:"pre_dp_plasma"`
	PostDPPlasma uint64 `json:"post_dp_plasma"`
}

type PlasmaVariablesJSON struct {
	MaxBasePlasmaInMomentum uint64 `json:"max_base_plasma_in_momentum"`
	FusedPlasmaTarget       uint64 `json:"fused_plasma_target"`
	PowPlasmaTarget         uint64 `json:"pow_plasma_target"`
	MaxPriceChangePercent   uint8  `json:"max_price_change_percent"`
	PriceChangeDenominator  uint8  `json:"price_change_denominator"`
}

type DynamicPriceStepVector struct {
	Name            string              `json:"name"`
	Vars            PlasmaVariablesJSON `json:"vars"`
	CurrentFusion   uint64              `json:"current_fusion_price"`
	CurrentWork     uint64              `json:"current_work_price"`
	UsedFusedPlasma uint64              `json:"used_fused_base_plasma"`
	UsedPowPlasma   uint64              `json:"used_pow_base_plasma"`
	NextFusionPrice uint64              `json:"next_fusion_price"`
	NextWorkPrice   uint64              `json:"next_work_price"`
}

type PriceTrajectoryPoint struct {
	Step            int    `json:"step"`
	UsedFusedPlasma uint64 `json:"used_fused_base_plasma"`
	UsedPowPlasma   uint64 `json:"used_pow_base_plasma"`
	FusionPrice     uint64 `json:"fusion_price"`
	WorkPrice       uint64 `json:"work_price"`
}

type ComputeBasePlasmaVector struct {
	Name             string `json:"name"`
	FusionPrice      uint64 `json:"fusion_price"`
	WorkPrice        uint64 `json:"work_price"`
	IsEmbeddedSender bool   `json:"is_embedded_sender"`
	BasePlasma       uint64 `json:"base_plasma"`
	FusedPlasma      uint64 `json:"fused_plasma"`
	Difficulty       uint64 `json:"difficulty"`
	OutFusedBase     uint64 `json:"out_fused_base_plasma"`
	OutPowBase       uint64 `json:"out_pow_base_plasma"`
}

// PriceLimitVectors holds inputs the price functions must survive although no block on a chain
// brings them: prices past 64 bits, and targets, denominators and prices of zero.
type PriceLimitVectors struct {
	NextPrice         []NextPriceVector         `json:"next_price"`
	ComputeBasePlasma []ComputeBasePlasmaVector `json:"compute_base_plasma"`
}

type NextPriceVector struct {
	Name         string              `json:"name"`
	Vars         PlasmaVariablesJSON `json:"vars"`
	Price        uint64              `json:"price"`
	UsedPlasma   uint64              `json:"used_plasma"`
	TargetPlasma uint64              `json:"target_plasma"`
	NextPrice    uint64              `json:"next_price"`
}

type ValidPriceVector struct {
	Name             string `json:"name"`
	MomentumVersion  uint64 `json:"momentum_version"`
	FusionPrice      uint64 `json:"fusion_price"`
	WorkPrice        uint64 `json:"work_price"`
	IsEmbeddedSender bool   `json:"is_embedded_sender"`
	BasePlasma       uint64 `json:"base_plasma"`
	FusedPlasma      uint64 `json:"fused_plasma"`
	Difficulty       uint64 `json:"difficulty"`
	Valid            bool   `json:"valid"`
}

type HigherPriceBlockInput struct {
	BasePlasma  uint64 `json:"base_plasma"`
	FusedPlasma uint64 `json:"fused_plasma"`
	Difficulty  uint64 `json:"difficulty"`
}

type HigherPriceVector struct {
	Name        string                `json:"name"`
	FusionPrice uint64                `json:"fusion_price"`
	WorkPrice   uint64                `json:"work_price"`
	BlockA      HigherPriceBlockInput `json:"block_a"`
	BlockB      HigherPriceBlockInput `json:"block_b"`
	Result      string                `json:"result"` // "higher", "same", "worse"
	Error       *string               `json:"error,omitempty"`
}

type BlockBasePlasmaVector struct {
	Name          string  `json:"name"`
	DPEnforced    bool    `json:"dp_enforced"`
	BlockType     uint64  `json:"block_type"`
	Address       string  `json:"address"`
	ToAddress     string  `json:"to_address"`
	DataLen       int     `json:"data_len"`
	DataHexPrefix string  `json:"data_hex_prefix"`
	BasePlasma    uint64  `json:"base_plasma"`
	Error         *string `json:"error,omitempty"`
}

// uint64LE is the little-endian target encoding CheckPoWNonce compares against.
func uint64LE(v uint64) []byte { return binary.LittleEndian.AppendUint64(nil, v) }

// difficultyForPlasma is the public answer of embedded.plasma.getRequiredPoWForAccountBlock
// (rpc/api_plasma.go), which v1 computes inline instead of exporting a helper.
func difficultyForPlasma(plasma uint64, isDP bool) (uint64, error) {
	if plasma > pow.MaxPoWPlasmaForAccountBlock(isDP) {
		return 0, pow.ErrForbiddenParam
	}
	return plasma * pow.PoWDifficultyPerPlasma, nil
}

func toPlasmaVarsJSON(v pow.PlasmaVariables) PlasmaVariablesJSON {
	return PlasmaVariablesJSON{
		MaxBasePlasmaInMomentum: v.MaxBasePlasmaInMomentum,
		FusedPlasmaTarget:       v.FusedPlasmaTarget,
		PowPlasmaTarget:         v.PowPlasmaTarget,
		MaxPriceChangePercent:   v.MaxPriceChangePercent,
		PriceChangeDenominator:  v.PriceChangeDenominator,
	}
}

func generatePriceLimits() PriceLimitVectors {
	var out PriceLimitVectors

	defaults := pow.DefaultPlasmaVariables()
	noDenominator := defaults
	noDenominator.PriceChangeDenominator = 0
	// The highest price a rise of 10% keeps below 2^64.
	last := uint64(math.MaxUint64 / 11 * 10)
	for _, c := range []struct {
		name                string
		vars                pow.PlasmaVariables
		price, used, target uint64
	}{
		{"rise_from_the_highest_price", defaults, math.MaxUint64, 200, 100},
		{"small_rise_from_the_highest_price", defaults, math.MaxUint64, 121, 100},
		{"unclamped_rise_past_64_bits", defaults, math.MaxUint64 - 1, 101, 100},
		{"rise_from_the_highest_price_with_all_plasma_used", defaults, math.MaxUint64, math.MaxUint64, 1},
		{"last_rise_that_fits", defaults, last, 1000, 100},
		{"first_rise_that_does_not_fit", defaults, last + 10, 1000, 100},
		{"fall_from_the_highest_price", defaults, math.MaxUint64, 0, 100},
		{"zero_target", defaults, 5000, 100, 0},
		{"zero_denominator_rise", noDenominator, 5000, 200, 100},
		{"zero_denominator_fall", noDenominator, 5000, 0, 100},
	} {
		out.NextPrice = append(out.NextPrice, NextPriceVector{
			Name:         c.name,
			Vars:         toPlasmaVarsJSON(c.vars),
			Price:        c.price,
			UsedPlasma:   c.used,
			TargetPlasma: c.target,
			NextPrice:    pow.NextResourcePrice(c.price, c.used, c.target, c.vars),
		})
	}

	for _, c := range []struct {
		name                    string
		fusionPrice, workPrice  uint64
		base, fused, difficulty uint64
	}{
		{"both_prices_zero", 0, 0, 21000, 10000, 11000 * 1500},
		{"fusion_price_zero", 0, 1000, 21000, 10000, 11000 * 1500},
		{"work_price_zero", 1000, 0, 21000, 10000, 11000 * 1500},
	} {
		fused, work := pow.ComputeBasePlasma(false, c.fused, c.difficulty, c.base, c.fusionPrice, c.workPrice, true)
		out.ComputeBasePlasma = append(out.ComputeBasePlasma, ComputeBasePlasmaVector{
			Name:         c.name,
			FusionPrice:  c.fusionPrice,
			WorkPrice:    c.workPrice,
			BasePlasma:   c.base,
			FusedPlasma:  c.fused,
			Difficulty:   c.difficulty,
			OutFusedBase: fused,
			OutPowBase:   work,
		})
	}
	return out
}

func generatePowDP() *PowDPVectors {
	defVars := pow.DefaultPlasmaVariables()
	out := &PowDPVectors{
		Meta: makeMeta("pow_dp"),
		Constants: PowDPConstants{
			AccountBlockBasePlasma:        pow.AccountBlockBasePlasma,
			ABByteDataPlasma:              pow.ABByteDataPlasma,
			EmbeddedSimplePlasma:          pow.EmbeddedSimplePlasma,
			EmbeddedWResponse:             pow.EmbeddedWResponsePlasma,
			EmbeddedWDoubleResponse:       pow.EmbeddedWDoubleResponsePlasma,
			PlasmaPerFusionUnit:           pow.PlasmaPerFusionUnit,
			CostPerFusionUnit:             pow.CostPerFusionUnit,
			PoWDifficultyPerPlasma:        pow.PoWDifficultyPerPlasma,
			MaxDataLength:                 pow.MaxDataLength,
			PreDPMaxFusionUnits:           pow.MaxFusionUnitsPerAccount(false),
			PreDPMaxFusionPlasma:          pow.MaxFusionPlasmaForAccount(false),
			PreDPMaxFusedAmount:           pow.MaxFusedAmountForAccount(false),
			PreDPMaxPoWPlasma:             pow.MaxPoWPlasmaForAccountBlock(false),
			PreDPMaxDifficulty:            pow.MaxDifficultyForAccountBlock(false),
			PostDPMaxFusionUnits:          pow.MaxFusionUnitsPerAccount(true),
			PostDPMaxFusionPlasma:         pow.MaxFusionPlasmaForAccount(true),
			PostDPMaxFusedAmount:          pow.MaxFusedAmountForAccount(true),
			PostDPMaxPoWPlasma:            pow.MaxPoWPlasmaForAccountBlock(true),
			PostDPMaxDifficulty:           pow.MaxDifficultyForAccountBlock(true),
			MinResourcePrice:              pow.MinResourcePrice,
			PriceScaleFactor:              pow.PriceScaleFactor,
			DefaultMaxBasePlasmaInMom:     pow.DefaultMaxBasePlasmaInMomentum,
			DefaultFusedPlasmaTarget:      pow.DefaultFusedPlasmaTarget,
			DefaultPowPlasmaTarget:        pow.DefaultPowPlasmaTarget,
			DefaultMaxPriceChangePercent:  pow.DefaultMaxPriceChangePercent,
			DefaultPriceChangeDenominator: pow.DefaultPriceChangeDenominator,
			DefaultMaxContractBlocks:      pillar.ComputeBudgets(true, defVars, nil).MaxContractBlocks,
		},
	}

	// 1. PoW Thresholds (pre-DP legacy int64 wrap vs post-DP unsigned uint64 — PR #346!)
	diffCases := []struct {
		name string
		d    uint64
	}{
		{"zero", 0},
		{"one", 1},
		{"two", 2},
		{"ten", 10},
		{"one_plasma_1500", pow.PoWDifficultyPerPlasma},
		{"base_block_21000_plasma", pow.AccountBlockBasePlasma * pow.PoWDifficultyPerPlasma},
		{"pre_dp_max_difficulty", pow.MaxDifficultyForAccountBlock(false)},
		{"u32_boundary", 1 << 32},
		{"max_int64", math.MaxInt64},
		{"two_pow_63_pr346", 1 << 63},
		{"two_pow_63_plus_1_pr346", (1 << 63) + 1},
		{"max_uint64_minus_2_pr346", math.MaxUint64 - 2},
		{"max_uint64_minus_1_pr346", math.MaxUint64 - 1},
		{"max_uint64_pr346", math.MaxUint64},
	}
	for _, dc := range diffCases {
		postU64 := pow.GetTargetByDifficulty(dc.d)
		legU64 := pow.GetTargetByDifficultyLegacy(dc.d)
		out.PoWThresholds = append(out.PoWThresholds, PoWThresholdVector{
			Name:               dc.name,
			Difficulty:         dc.d,
			PostDPThresholdU64: postU64,
			PostDPTargetLEHex:  toHex(uint64LE(postU64)),
			LegacyThresholdU64: legU64,
			LegacyTargetLEHex:  toHex(uint64LE(legU64)),
			DivergesPreVsPost:  postU64 != legU64,
		})
	}

	// 2. Deterministic PoW Nonce Checks (both valid & invalid + PR #346 divergence cases)
	prevHash := types.NewHash([]byte("pow-prev-block"))
	baseBlock := func(d uint64) *nom.AccountBlock {
		return &nom.AccountBlock{
			Address:      User6.Address,
			PreviousHash: prevHash,
			Difficulty:   d,
		}
	}
	findNonce := func(d uint64, pred func(*nom.AccountBlock) bool) nom.Nonce {
		b := baseBlock(d)
		for i := uint64(0); i < 500000; i++ {
			binary.LittleEndian.PutUint64(b.Nonce.Data[:], i)
			if pred(b) {
				return b.Nonce
			}
		}
		panic(fmt.Sprintf("failed to find deterministic nonce for difficulty %d", d))
	}
	recordNonceCase := func(name string, d uint64, nonce nom.Nonce) {
		b := baseBlock(d)
		b.Nonce = nonce
		dh := pow.GetDataHash(b.Address, b.PreviousHash)
		digest := pow.GetPoWDigest(nonce, dh)
		digest8 := digest[:8]
		out.PoWNonceChecks = append(out.PoWNonceChecks, PoWNonceCheckVector{
			Name:                name,
			Address:             b.Address.String(),
			PreviousHash:        b.PreviousHash.String(),
			DataHashHex:         dh.String(),
			Difficulty:          d,
			NonceHex:            toHex(nonce.Data[:]),
			DigestFirst8Hex:     toHex(digest8),
			DigestLEU64:         binary.LittleEndian.Uint64(digest8),
			CheckPoWNonce:       pow.CheckPoWNonce(b),
			CheckPoWNonceLegacy: pow.CheckPoWNonceLegacy(b),
		})
	}

	recordNonceCase("diff_0_zero_nonce_always_valid", 0, nom.Nonce{})
	recordNonceCase("diff_1_zero_nonce_valid", 1, nom.Nonce{})
	recordNonceCase("diff_10_valid", 10, findNonce(10, pow.CheckPoWNonce))
	recordNonceCase("diff_10_invalid", 10, findNonce(10, func(b *nom.AccountBlock) bool { return !pow.CheckPoWNonce(b) }))
	recordNonceCase("diff_1500_valid", 1500, findNonce(1500, pow.CheckPoWNonce))
	recordNonceCase("diff_1500_invalid", 1500, findNonce(1500, func(b *nom.AccountBlock) bool { return !pow.CheckPoWNonce(b) }))
	recordNonceCase("diff_31500_valid_21_plasma", 31500, findNonce(31500, pow.CheckPoWNonce))
	recordNonceCase("diff_31500_invalid", 31500, findNonce(31500, func(b *nom.AccountBlock) bool { return !pow.CheckPoWNonce(b) }))
	// PR #346 cases: difficulty >= 2^63 where legacy wraps and accepts while post-DP rejects!
	recordNonceCase("pr346_2pow63_legacy_valid_post_invalid", 1<<63, findNonce(1<<63, func(b *nom.AccountBlock) bool {
		return pow.CheckPoWNonceLegacy(b) && !pow.CheckPoWNonce(b)
	}))
	recordNonceCase("pr346_max_u64_minus_1_legacy_valid_post_invalid", math.MaxUint64-1, findNonce(math.MaxUint64-1, func(b *nom.AccountBlock) bool {
		return pow.CheckPoWNonceLegacy(b) && !pow.CheckPoWNonce(b)
	}))
	recordNonceCase("pr346_max_u64_minus_1_legacy_invalid_post_invalid", math.MaxUint64-1, findNonce(math.MaxUint64-1, func(b *nom.AccountBlock) bool {
		return !pow.CheckPoWNonceLegacy(b) && !pow.CheckPoWNonce(b)
	}))
	recordNonceCase("pr346_max_u64_legacy_accepts_zero_nonce_post_invalid", math.MaxUint64, nom.Nonce{})

	// 3. Difficulty <-> Plasma & FusedAmount -> Plasma conversions (pre-DP vs post-DP)
	for _, dc := range []struct {
		name string
		d    uint64
	}{
		{"zero", 0},
		{"below_one_plasma_1499", 1499},
		{"one_plasma_1500", 1500},
		{"base_block_31500000", pow.AccountBlockBasePlasma * pow.PoWDifficultyPerPlasma},
		{"pre_dp_cap", pow.MaxDifficultyForAccountBlock(false)},
		{"pre_dp_cap_plus_1500", pow.MaxDifficultyForAccountBlock(false) + 1500},
		{"post_dp_mid", 1_000_000 * pow.PoWDifficultyPerPlasma},
		{"post_dp_cap", pow.MaxDifficultyForAccountBlock(true)},
		{"max_uint64", math.MaxUint64},
	} {
		out.DifficultyConversions = append(out.DifficultyConversions, DifficultyConvVector{
			Name:         dc.name,
			Difficulty:   dc.d,
			PreDPPlasma:  pow.PoWPlasma(dc.d, false),
			PostDPPlasma: pow.PoWPlasma(dc.d, true),
		})
	}

	for _, pc := range []struct {
		name string
		p    uint64
	}{
		{"zero", 0},
		{"one", 1},
		{"base_21000", pow.AccountBlockBasePlasma},
		{"pre_dp_max_94500", pow.MaxPoWPlasmaForAccountBlock(false)},
		{"pre_dp_max_plus_1", pow.MaxPoWPlasmaForAccountBlock(false) + 1},
		{"post_dp_max", pow.MaxPoWPlasmaForAccountBlock(true)},
		{"post_dp_max_plus_1", pow.MaxPoWPlasmaForAccountBlock(true) + 1},
	} {
		dPre, errPre := difficultyForPlasma(pc.p, false)
		dPost, errPost := difficultyForPlasma(pc.p, true)
		out.RequiredPlasmaToDiff = append(out.RequiredPlasmaToDiff, PlasmaToDiffVector{
			Name:           pc.name,
			RequiredPlasma: pc.p,
			PreDPDiff:      dPre,
			PreDPErr:       errStr(errPre),
			PostDPDiff:     dPost,
			PostDPErr:      errStr(errPost),
		})
	}

	oneQsr := int64(pow.CostPerFusionUnit)
	overMaxU64 := new(big.Int).Add(new(big.Int).SetUint64(math.MaxUint64), big.NewInt(1))
	for _, fc := range []struct {
		name string
		amt  *big.Int
	}{
		{"nil", nil},
		{"negative_1_qsr", big.NewInt(-1 * oneQsr)},
		{"zero", big.NewInt(0)},
		{"half_qsr", big.NewInt(oneQsr / 2)},
		{"1_qsr", big.NewInt(1 * oneQsr)},
		{"10_qsr", big.NewInt(10 * oneQsr)},
		{"4999_qsr", big.NewInt(4999 * oneQsr)},
		{"5000_qsr_pre_dp_cap", big.NewInt(5000 * oneQsr)},
		{"5001_qsr", big.NewInt(5001 * oneQsr)},
		{"100000_qsr", big.NewInt(100000 * oneQsr)},
		{"post_dp_cap", new(big.Int).SetUint64(pow.MaxFusedAmountForAccount(true))},
		{"over_max_u64", overMaxU64},
	} {
		// A nil or negative amount has no Uint256 form; v1 holds zero in its place.
		dec, amount := "nil", common.Uint256{}
		if fc.amt != nil {
			dec = fc.amt.String()
			if fc.amt.Sign() > 0 {
				amount = bigToU256(fc.amt)
			}
		}
		out.FusedAmountConversions = append(out.FusedAmountConversions, FusedAmountConvVector{
			Name:         fc.name,
			AmountDec:    dec,
			AmountIsNil:  fc.amt == nil,
			PreDPPlasma:  pow.FusionPlasmaForQsr(amount, false),
			PostDPPlasma: pow.FusionPlasmaForQsr(amount, true),
		})
	}

	// 4. Dynamic Plasma NextFusionPrice & NextWorkPrice across utilization levels
	priceStepSpecs := []struct {
		name      string
		vars      pow.PlasmaVariables
		curFusion uint64
		curWork   uint64
		usedFused uint64
		usedPow   uint64
	}{
		{"floor_zero_util", defVars, 1000, 1000, 0, 0},
		{"floor_exact_target", defVars, 1000, 1000, defVars.FusedPlasmaTarget, defVars.PowPlasmaTarget},
		{"floor_50pct_target", defVars, 1000, 1000, defVars.FusedPlasmaTarget / 2, defVars.PowPlasmaTarget / 2},
		{"floor_150pct_target", defVars, 1000, 1000, defVars.FusedPlasmaTarget * 3 / 2, defVars.PowPlasmaTarget * 3 / 2},
		{"floor_200pct_target", defVars, 1000, 1000, defVars.FusedPlasmaTarget * 2, defVars.PowPlasmaTarget * 2},
		{"floor_400pct_max_cap_clamped", defVars, 1000, 1000, defVars.MaxBasePlasmaInMomentum, defVars.MaxBasePlasmaInMomentum},
		{"elevated_zero_util_decay", defVars, 10000, 5000, 0, 0},
		{"elevated_99pct_target", defVars, 10000, 5000, defVars.FusedPlasmaTarget - 10500, defVars.PowPlasmaTarget - 10500},
		{"elevated_101pct_target", defVars, 10000, 5000, defVars.FusedPlasmaTarget + 10500, defVars.PowPlasmaTarget + 10500},
		{"elevated_1000pct_clamped_10pct", defVars, 10000, 5000, defVars.FusedPlasmaTarget * 10, defVars.PowPlasmaTarget * 10},
		{"near_floor_clamped_to_1000", defVars, 1010, 1001, 0, 0},
		{"huge_price_no_u64_overflow", defVars, 1 << 50, 1 << 50, defVars.MaxBasePlasmaInMomentum, 0},
		{
			"custom_vars_fast_step_50pct_denom_2",
			pow.PlasmaVariables{
				MaxBasePlasmaInMomentum: 2100000,
				FusedPlasmaTarget:       525000,
				PowPlasmaTarget:         525000,
				MaxPriceChangePercent:   50,
				PriceChangeDenominator:  2,
			},
			20000, 20000, 0, 2100000,
		},
	}
	for _, ps := range priceStepSpecs {
		out.DynamicPriceSteps = append(out.DynamicPriceSteps, DynamicPriceStepVector{
			Name:            ps.name,
			Vars:            toPlasmaVarsJSON(ps.vars),
			CurrentFusion:   ps.curFusion,
			CurrentWork:     ps.curWork,
			UsedFusedPlasma: ps.usedFused,
			UsedPowPlasma:   ps.usedPow,
			NextFusionPrice: pow.NextResourcePrice(ps.curFusion, ps.usedFused, ps.vars.FusedPlasmaTarget, ps.vars),
			NextWorkPrice:   pow.NextResourcePrice(ps.curWork, ps.usedPow, ps.vars.PowPlasmaTarget, ps.vars),
		})
	}

	// 20-step trajectory: 10 full momentums (4x target fused, 2x target pow) then 10 empty momentums
	curF, curW := pow.MinResourcePrice, pow.MinResourcePrice
	for step := 1; step <= 20; step++ {
		var uF, uW uint64
		if step <= 10 {
			uF = defVars.MaxBasePlasmaInMomentum
			uW = defVars.PowPlasmaTarget * 2
		}
		curF = pow.NextResourcePrice(curF, uF, defVars.FusedPlasmaTarget, defVars)
		curW = pow.NextResourcePrice(curW, uW, defVars.PowPlasmaTarget, defVars)
		out.DynamicPriceTrajectory = append(out.DynamicPriceTrajectory, PriceTrajectoryPoint{
			Step:            step,
			UsedFusedPlasma: uF,
			UsedPowPlasma:   uW,
			FusionPrice:     curF,
			WorkPrice:       curW,
		})
	}

	// 5. ComputeBasePlasma attribution cases
	for _, cb := range []struct {
		name            string
		fp, wp          uint64
		embedded        bool
		base, fus, diff uint64
	}{
		{"embedded_sender_always_zero", 2500, 4000, true, 52500, 0, 0},
		{"pure_fused", 2500, 4000, false, 21000, 52500, 0},
		{"pure_pow", 2500, 4000, false, 21000, 0, 84000 * 1500},
		{"mixed_50_50_equal_prices", 1000, 1000, false, 21000, 10500, 10500 * 1500},
		{"mixed_unequal_prices_rounding", 3000, 1500, false, 21001, 20000, 10000 * 1500},
		{"mixed_small_fused_large_pow", 5000, 1000, false, 52500, 1000, 200000 * 1500},
	} {
		addr := User1.Address
		if cb.embedded {
			addr = types.PlasmaContract
		}
		baseFused, baseWork := pow.ComputeBasePlasma(types.IsEmbeddedAddress(addr), cb.fus, cb.diff, cb.base, cb.fp, cb.wp, true)
		out.ComputeBasePlasmaCases = append(out.ComputeBasePlasmaCases, ComputeBasePlasmaVector{
			Name:             cb.name,
			FusionPrice:      cb.fp,
			WorkPrice:        cb.wp,
			IsEmbeddedSender: cb.embedded,
			BasePlasma:       cb.base,
			FusedPlasma:      cb.fus,
			Difficulty:       cb.diff,
			OutFusedBase:     baseFused,
			OutPowBase:       baseWork,
		})
	}

	// 6. ValidPrice cases (including v1 fallback, exact floor, floor-1, mixed, and u64-overflowing fusionPrice!)
	for _, vp := range []struct {
		name            string
		ver             uint64
		fp, wp          uint64
		embedded        bool
		base, fus, diff uint64
	}{
		{"v1_context_ignores_elevated_prices_uses_floor_1000", 1, 99999, 99999, false, 21000, 21000, 0},
		{"v2_embedded_always_valid", 2, 50000, 50000, true, 52500, 0, 0},
		{"v2_floor_exact_fused", 2, 1000, 1000, false, 21000, 21000, 0},
		{"v2_floor_one_short_fused_invalid", 2, 1000, 1000, false, 21000, 20999, 0},
		{"v2_elevated_2_5x_exact_fused", 2, 2500, 1000, false, 21000, 52500, 0},
		{"v2_elevated_2_5x_one_short_invalid", 2, 2500, 1000, false, 21000, 52499, 0},
		{"v2_elevated_work_3x_exact_pow", 2, 1000, 3000, false, 21000, 0, 63000 * 1500},
		{"v2_elevated_work_3x_one_short_pow_invalid", 2, 1000, 3000, false, 21000, 0, 62999 * 1500},
		{"v2_mixed_fused_and_pow_valid", 2, 2000, 4000, false, 21000, 21000, 42000 * 1500},
		{"v2_mixed_fused_and_pow_invalid", 2, 2000, 4000, false, 21000, 21000, 41999 * 1500},
		// Non-multiple-of-1000 price testing integer truncation of floor: 21000 * 1001 / 1000 = 21021
		{"v2_truncation_floor_exact_1001", 2, 1001, 1000, false, 21000, 21021, 0},
		{"v2_truncation_floor_minus_1_1001", 2, 1001, 1000, false, 21000, 21020, 0},
		// Huge fusionPrice where 21000 * fusionPrice > MaxUint64 (big.Int arithmetic required!)
		{"v2_huge_price_bigint_overflow_guard_invalid", 2, math.MaxUint64 / 100, 1000, false, 21000, 1_000_000_000, 0},
	} {
		addr := User1.Address
		if vp.embedded {
			addr = types.PillarContract
		}
		pF, pW := pow.ActivePrices(vp.ver, vp.fp, vp.wp)
		// The verifier skips the price check for embedded senders.
		valid := types.IsEmbeddedAddress(addr) || pow.ValidPrice(vp.fus, vp.diff, vp.base, pF, pW, true)
		out.ValidPriceCases = append(out.ValidPriceCases, ValidPriceVector{
			Name:             vp.name,
			MomentumVersion:  vp.ver,
			FusionPrice:      vp.fp,
			WorkPrice:        vp.wp,
			IsEmbeddedSender: vp.embedded,
			BasePlasma:       vp.base,
			FusedPlasma:      vp.fus,
			Difficulty:       vp.diff,
			Valid:            valid,
		})
	}

	// 7. HigherPrice comparison cases
	for _, hp := range []struct {
		name   string
		fp, wp uint64
		a, b   HigherPriceBlockInput
	}{
		{"a_strictly_higher_fused", 2000, 1000, HigherPriceBlockInput{21000, 50000, 0}, HigherPriceBlockInput{21000, 42000, 0}},
		{"equal_ratio_different_base", 2000, 1000, HigherPriceBlockInput{21000, 42000, 0}, HigherPriceBlockInput{42000, 84000, 0}},
		{"a_worse_than_b", 2000, 1000, HigherPriceBlockInput{21000, 42000, 0}, HigherPriceBlockInput{21000, 0, 22000 * 1500}},
		{"mixed_prices_pow_beats_fused", 1000, 3000, HigherPriceBlockInput{21000, 0, 64000 * 1500}, HigherPriceBlockInput{21000, 21000, 0}},
	} {
		_, err := pow.HigherPrice(
			hp.a.FusedPlasma, hp.a.Difficulty, hp.a.BasePlasma,
			hp.b.FusedPlasma, hp.b.Difficulty, hp.b.BasePlasma,
			hp.fp, hp.wp, true,
		)
		res := "higher"
		if err == pow.ErrBlockPriceSame {
			res = "same"
		} else if err == pow.ErrBlockPriceWorse {
			res = "worse"
		}
		out.HigherPriceCases = append(out.HigherPriceCases, HigherPriceVector{
			Name:        hp.name,
			FusionPrice: hp.fp,
			WorkPrice:   hp.wp,
			BlockA:      hp.a,
			BlockB:      hp.b,
			Result:      res,
			Error:       errStr(err),
		})
	}

	// 8. GetBasePlasmaForAccountBlock (pre-DP vs post-DP: user send/recv, embedded send with data surcharge post-DP!)
	fuseData := must(plasma.ABI().PackMethod("Fuse", User1.Address))
	sporkLongData := must(spork.ABI().PackMethod("CreateSpork", "spork-name-long", "a longer spork description exceeding one word boundary for base plasma check"))
	oversizeData := make([]byte, pow.MaxDataLength+1)
	copy(oversizeData[:4], fuseData[:4])

	for _, dpEnforced := range []bool{false, true} {
		tag, mask := "pre_dp", uint8(0)
		if dpEnforced {
			mask = uint8(pow.SporkBitDynamicPlasma)
			tag = "post_dp"
		}
		blocks := []struct {
			name string
			b    *nom.AccountBlock
		}{
			{"embedded_sender_zero", &nom.AccountBlock{BlockType: nom.BlockTypeContractSend, Address: types.PlasmaContract, ToAddress: User1.Address}},
			{"user_receive", &nom.AccountBlock{BlockType: nom.BlockTypeUserReceive, Address: User1.Address}},
			{"user_send_empty_data", &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, Address: User1.Address, ToAddress: User2.Address}},
			{"user_send_100_bytes", &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, Address: User1.Address, ToAddress: User2.Address, Data: make([]byte, 100)}},
			{"user_send_max_16kb", &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, Address: User1.Address, ToAddress: User2.Address, Data: make([]byte, pow.MaxDataLength)}},
			{"user_send_over_16kb_error", &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, Address: User1.Address, ToAddress: User2.Address, Data: make([]byte, pow.MaxDataLength+1)}},
			{"embedded_plasma_fuse_36_bytes", &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, Address: User1.Address, ToAddress: types.PlasmaContract, Data: fuseData}},
			{"embedded_spork_create_long_args", &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, Address: User1.Address, ToAddress: types.SporkContract, Data: sporkLongData}},
			{"embedded_oversize_data", &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, Address: User1.Address, ToAddress: types.PlasmaContract, Data: oversizeData}},
		}
		for _, bc := range blocks {
			bp, err := pow.GetBasePlasmaForAccountBlock(bc.b, mask)
			prefixLen := len(bc.b.Data)
			if prefixLen > 16 {
				prefixLen = 16
			}
			out.BlockBasePlasmaCases = append(out.BlockBasePlasmaCases, BlockBasePlasmaVector{
				Name:          tag + "_" + bc.name,
				DPEnforced:    dpEnforced,
				BlockType:     bc.b.BlockType,
				Address:       bc.b.Address.String(),
				ToAddress:     bc.b.ToAddress.String(),
				DataLen:       len(bc.b.Data),
				DataHexPrefix: toHex(bc.b.Data[:prefixLen]),
				BasePlasma:    bp,
				Error:         errStr(err),
			})
		}
	}

	out.PriceLimits = generatePriceLimits()
	return out
}
