// Command gen-genesis-v1 writes the genesis vectors consumed by
// crates/zenon-genesis/tests/go_v1_parity.rs. It imports go-zenon-v1 internal
// packages, so run.sh copies it into an exported go-zenon-v1 tree to run it.
package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"strings"

	"github.com/0x3639/go-zenon-v1/internal/genesis"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/types"
)

// outcome is what go-zenon-v1 makes of one genesis document.
type outcome struct {
	// Stage that refused the document: "", "parse" or "check".
	ErrorStage   string `json:"error_stage"`
	Error        string `json:"error"`
	GenesisHash  string `json:"genesis_hash"`
	SporkAddress string `json:"spork_address"`
	// Value stored under PlasmaContract storage key [0x03] ("" when absent).
	PlasmaVariablesHex string `json:"plasma_variables_hex"`
}

type embeddedCase struct {
	Name            string          `json:"name"`
	ChainIdentifier uint64          `json:"chain_identifier"`
	Variables       json.RawMessage `json:"variables"`
	outcome
}

type documentCase struct {
	Name string `json:"name"`
	JSON string `json:"json"`
	outcome
}

type profileCase struct {
	Name                    string `json:"name"`
	MaxBasePlasmaInMomentum uint64 `json:"max_base_plasma_in_momentum"`
	FusedPlasmaTarget       uint64 `json:"fused_plasma_target"`
	PowPlasmaTarget         uint64 `json:"pow_plasma_target"`
	MaxPriceChangePercent   uint8  `json:"max_price_change_percent"`
	PriceChangeDenominator  uint8  `json:"price_change_denominator"`
}

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func run(cfg *genesis.GenesisConfig) outcome {
	if err := genesis.CheckGenesis(cfg); err != nil {
		return outcome{ErrorStage: "check", Error: err.Error()}
	}
	res, err := genesis.BuildGenesis(cfg)
	must(err)
	out := outcome{
		GenesisHash:  res.GenesisHash.String(),
		SporkAddress: genesis.EffectiveSporkAddress(cfg).String(),
	}
	key := append([]byte{0x03}, types.PlasmaContract[:]...)
	if raw, ok := res.MomentumPatch.Get(append(key, 0x04, 0x03)); ok {
		out.PlasmaVariablesHex = hex.EncodeToString(raw.Value)
	}
	return out
}

func runDocument(name, doc string) documentCase {
	c := documentCase{Name: name, JSON: doc}
	cfg, err := genesis.ParseGenesisJSON([]byte(doc))
	if err != nil {
		c.outcome = outcome{ErrorStage: "parse", Error: err.Error()}
	} else {
		c.outcome = run(cfg)
	}
	return c
}

func main() {
	profileNames := []string{
		pow.PlasmaProfileDefault, pow.PlasmaProfileFlat, pow.PlasmaProfileStress, pow.PlasmaProfileHigh,
	}
	var profiles []profileCase
	var embedded []embeddedCase
	addEmbedded := func(name string, chainID uint64, vars *genesis.PlasmaVariablesGenesisInfo) {
		cfg, err := genesis.LoadEmbeddedAlphanetGenesis()
		must(err)
		cfg.ChainIdentifier = chainID
		cfg.PlasmaConfig.Variables = vars
		raw, err := json.Marshal(vars)
		must(err)
		embedded = append(embedded, embeddedCase{name, chainID, raw, run(cfg)})
	}
	addEmbedded("alphanet", 1, nil)
	addEmbedded("no-variables", 99, nil)
	for _, name := range profileNames {
		v, ok := pow.PlasmaVariablesForProfile(name)
		if !ok {
			panic(name)
		}
		profiles = append(profiles, profileCase{
			name, v.MaxBasePlasmaInMomentum, v.FusedPlasmaTarget, v.PowPlasmaTarget,
			v.MaxPriceChangePercent, v.PriceChangeDenominator,
		})
		addEmbedded(name, 99, genesis.PlasmaVariablesGenesisFromPow(v))
	}
	flat, _ := pow.PlasmaVariablesForProfile(pow.PlasmaProfileFlat)
	addEmbedded("alphanet-flat", 1, genesis.PlasmaVariablesGenesisFromPow(flat))

	addr := func(tag byte) string {
		var a types.Address
		a[19] = tag
		return a.String()
	}
	hash := func(tag byte) string { return strings.Repeat(fmt.Sprintf("%02x", tag), 32) }
	znn, qsr := types.ZnnTokenStandard.String(), types.QsrTokenStandard.String()
	token := func(zts, supply string) string {
		return `{"owner":"` + types.TokenContract.String() + `","tokenName":"T","tokenSymbol":"T","tokenDomain":"zenon.network",` +
			`"totalSupply":` + supply + `,"maxSupply":100000000000,"decimals":8,"isMintable":true,"isBurnable":true,"isUtility":true,"tokenStandard":"` + zts + `"}`
	}
	// Every section of one small document, overridable per case.
	doc := func(over map[string]string) string {
		sections := [][2]string{
			{"ChainIdentifier", "99"},
			{"ExtraData", `"go-zenon-v1 shapes"`},
			{"GenesisTimestampSec", "1700000000"},
			{"SporkAddress", `"` + addr(1) + `"`},
			{"PillarConfig", `{"Pillars":[],"Delegations":[],"LegacyEntries":[{"keyIdHash":"` + hash(0x31) + `","pillarCount":4}]}`},
			{"TokenConfig", `{"Tokens":[` + token(znn, "500") + `,` + token(qsr, "3000000000") + `]}`},
			{"PlasmaConfig", `{"Fusions":[{"owner":"` + addr(2) + `","id":"` + hash(0x21) + `","amount":2000000000,"withdrawHeight":7,"beneficiaryAddress":"` + addr(3) + `"}]}`},
			{"SwapConfig", `{"Entries":[{"keyIdHash":"` + hash(0x61) + `","znn":999,"qsr":888},{"keyIdHash":"` + hash(0x62) + `","znn":10,"qsr":20}]}`},
			{"GenesisBlocks", `{"Blocks":` + blocks(addr, znn, qsr, "500") + `}`},
		}
		var b strings.Builder
		for _, s := range sections {
			v := s[1]
			if o, ok := over[s[0]]; ok {
				v = o
			}
			if v == "" {
				continue
			}
			if b.Len() > 0 {
				b.WriteByte(',')
			}
			b.WriteString(`"` + s[0] + `":` + v)
		}
		return "{" + b.String() + "}"
	}
	plasma := func(extra string) map[string]string {
		return map[string]string{"PlasmaConfig": `{"Fusions":[{"owner":"` + addr(2) + `","id":"` + hash(0x21) +
			`","amount":2000000000,"withdrawHeight":7,"beneficiaryAddress":"` + addr(3) + `"}]` + extra + `}`}
	}
	vars := func(m, f, p, pct, den string) map[string]string {
		return plasma(`,"Variables":{"MaxBasePlasmaInMomentum":` + m + `,"FusedPlasmaTarget":` + f + `,"PowPlasmaTarget":` + p +
			`,"MaxPriceChangePercent":` + pct + `,"PriceChangeDenominator":` + den + `}`)
	}
	with := func(m map[string]string, k, v string) map[string]string { m[k] = v; return m }
	list := blocks(addr, znn, qsr, "500")

	variableDocuments := []documentCase{
		runDocument("no-variables", doc(nil)),
		runDocument("variables-null", doc(plasma(`,"Variables":null`))),
		runDocument("variables-empty", doc(plasma(`,"Variables":{}`))),
		runDocument("variables-min", doc(vars("210000", "1", "1", "1", "1"))),
		runDocument("variables-max", doc(vars("2100000000", "2099999999", "1", "100", "100"))),
		runDocument("variables-key-case", doc(plasma(`,"variables":{"maxbaseplasmainmomentum":25200000,"FUSEDPLASMATARGET":21000000,"powPlasmaTarget":1050000,"maxPriceChangePercent":10,"priceChangeDenominator":20}`))),
		runDocument("variables-repeated-key", doc(plasma(`,"Variables":{"MaxBasePlasmaInMomentum":25200000,"FusedPlasmaTarget":21000000},"Variables":{"PowPlasmaTarget":1050000,"MaxPriceChangePercent":10,"PriceChangeDenominator":20}`))),
		runDocument("variables-max-too-low", doc(vars("209999", "1", "1", "10", "20"))),
		runDocument("variables-max-too-high", doc(vars("2100000001", "1", "1", "10", "20"))),
		runDocument("variables-fused-above-max", doc(vars("210000", "210001", "1", "10", "20"))),
		runDocument("variables-pow-above-rest", doc(vars("210000", "105000", "105001", "10", "20"))),
		runDocument("variables-pow-u64-max", doc(vars("210000", "105000", "18446744073709551615", "10", "20"))),
		runDocument("variables-fused-zero", doc(vars("210000", "0", "1", "10", "20"))),
		runDocument("variables-pow-zero", doc(vars("210000", "1", "0", "10", "20"))),
		runDocument("variables-percent-zero", doc(vars("210000", "1", "1", "0", "20"))),
		runDocument("variables-percent-101", doc(vars("210000", "1", "1", "101", "20"))),
		runDocument("variables-denominator-zero", doc(vars("210000", "1", "1", "10", "0"))),
		runDocument("variables-denominator-101", doc(vars("210000", "1", "1", "10", "101"))),
		runDocument("variables-percent-256", doc(vars("210000", "1", "1", "256", "20"))),
		runDocument("variables-not-object", doc(plasma(`,"Variables":[]`))),
		runDocument("variables-valid-on-alphanet", doc(with(vars("210000", "1", "1", "10", "20"), "ChainIdentifier", "1"))),
		runDocument("variables-invalid-on-alphanet", doc(with(vars("1", "1", "1", "10", "20"), "ChainIdentifier", "1"))),
		runDocument("variables-chain-id-zero", doc(with(vars("210000", "1", "1", "10", "20"), "ChainIdentifier", "0"))),
		// Error order: a broken fusion wins over broken variables, which win over a wrong contract balance.
		runDocument("order-fusion-before-variables", doc(map[string]string{"PlasmaConfig": `{"Fusions":[{"owner":"` + addr(2) + `","id":"` + hash(0x21) + `","amount":1,"withdrawHeight":7,"beneficiaryAddress":"` + addr(3) + `"}],"Variables":{}}`})),
		runDocument("order-variables-before-balance", doc(map[string]string{"PlasmaConfig": `{"Fusions":[],"Variables":{}}`})),
	}
	// Accepted spellings of the other sections: every valid one describes the "canonical" genesis.
	shapeDocuments := []documentCase{
		runDocument("canonical", doc(nil)),
		runDocument("blocks-array", doc(map[string]string{"GenesisBlocks": list})),
		runDocument("blocks-array-empty", doc(map[string]string{"GenesisBlocks": "[]"})),
		runDocument("blocks-string", doc(map[string]string{"GenesisBlocks": `"x"`})),
		runDocument("blocks-array-no-spork", doc(map[string]string{"SporkAddress": "", "GenesisBlocks": list})),
		runDocument("nested-spork-only", doc(map[string]string{"SporkAddress": "", "GenesisBlocks": `{"SporkAddress":"` + addr(9) + `","Blocks":` + list + `}`})),
		runDocument("nested-spork-top-level-null", doc(map[string]string{"SporkAddress": "null", "GenesisBlocks": `{"Blocks":` + list + `,"sporkaddress":"` + addr(9) + `"}`})),
		runDocument("nested-spork-top-level-wins", doc(map[string]string{"GenesisBlocks": `{"SporkAddress":"` + addr(9) + `","Blocks":` + list + `}`})),
		runDocument("nested-spork-malformed", doc(map[string]string{"GenesisBlocks": `{"SporkAddress":"z1bad","Blocks":` + list + `}`})),
		runDocument("legacy-aliases", doc(map[string]string{"PillarConfig": `{"Pillars":[],"Delegations":[],"LegacyPillars":[{"KeyIdHash":"` + hash(0x31) + `","NumPillars":4}]}`})),
		runDocument("fusion-aliases", doc(map[string]string{"PlasmaConfig": `{"Fusions":[{"Owner":"` + addr(2) + `","Id":"` + hash(0x21) + `","Amount":2000000000,"ExpirationHeight":7,"Beneficiary":"` + addr(3) + `"}]}`})),
		runDocument("swap-object", doc(map[string]string{"SwapConfig": `{"Entries":{"` + hash(0x62) + `":{"znn":10,"qsr":20},"` + hash(0x61) + `":{"znn":1,"qsr":2},"` + hash(0x61) + `":{"Znn":999,"Qsr":888}}}`})),
		runDocument("swap-object-bad-key", doc(map[string]string{"SwapConfig": `{"Entries":{"61":{"znn":1,"qsr":2}}}`})),
		runDocument("swap-string", doc(map[string]string{"SwapConfig": `{"Entries":"x"}`})),
		runDocument("string-amounts", doc(map[string]string{
			"TokenConfig":   `{"Tokens":[` + token(znn, `"500"`) + `,` + token(qsr, `"3000000000"`) + `]}`,
			"PlasmaConfig":  `{"Fusions":[{"owner":"` + addr(2) + `","id":"` + hash(0x21) + `","amount":"2000000000","withdrawHeight":7,"beneficiaryAddress":"` + addr(3) + `"}]}`,
			"SwapConfig":    `{"Entries":[{"keyIdHash":"` + hash(0x61) + `","znn":"999","qsr":"888"},{"keyIdHash":"` + hash(0x62) + `","znn":"10","qsr":"20"}]}`,
			"GenesisBlocks": `{"Blocks":` + blocks(addr, znn, qsr, `"500"`) + `}`,
		})),
		runDocument("string-amount-empty", doc(map[string]string{"GenesisBlocks": `{"Blocks":` + blocks(addr, znn, qsr, `""`) + `}`})),
		runDocument("string-amount-hex", doc(map[string]string{"GenesisBlocks": `{"Blocks":` + blocks(addr, znn, qsr, `"0x1f4"`) + `}`})),
		runDocument("string-amount-negative", doc(map[string]string{"GenesisBlocks": `{"Blocks":` + blocks(addr, znn, qsr, `"-500"`) + `}`})),
		runDocument("string-amount-spaces", doc(map[string]string{"GenesisBlocks": `{"Blocks":` + blocks(addr, znn, qsr, `" 500 "`) + `}`})),
		runDocument("string-amount-leading-zero", doc(map[string]string{"GenesisBlocks": `{"Blocks":` + blocks(addr, znn, qsr, `"0500"`) + `}`})),
		runDocument("string-amount-plus", doc(map[string]string{"GenesisBlocks": `{"Blocks":` + blocks(addr, znn, qsr, `"+500"`) + `}`})),
	}

	enc := json.NewEncoder(os.Stdout)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", "  ")
	must(enc.Encode(map[string]any{
		"generator":          "tools/go-v1-genesis/run.sh",
		"source":             "github.com/0x3639/go-zenon-v1@" + os.Getenv("GO_ZENON_V1_COMMIT"),
		"profiles":           profiles,
		"embedded":           embedded,
		"variable_documents": variableDocuments,
		"shape_documents":    shapeDocuments,
	}))
}

func blocks(addr func(byte) string, znn, qsr, znnAmount string) string {
	return `[{"Address":"` + types.PillarContract.String() + `","BalanceList":{}},` +
		`{"Address":"` + types.PlasmaContract.String() + `","BalanceList":{"` + qsr + `":2000000000}},` +
		`{"Address":"` + addr(4) + `","BalanceList":{"` + znn + `":` + znnAmount + `,"` + qsr + `":1000000000}}]`
}
