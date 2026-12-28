// Command gen-genesis-v1 writes the genesis vectors consumed by
// crates/zenon-genesis/tests/go_v1_parity.rs. It imports go-zenon-v1 internal
// packages, so run.sh copies it into an exported go-zenon-v1 tree to run it.
package main

import (
	_ "embed"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/0x3639/go-zenon-v1/internal/common"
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
	JSON string `json:"json,omitempty"`
	// Set instead of JSON for a document that is not valid UTF-8.
	JSONHex string `json:"json_hex,omitempty"`
	outcome
}

// Documents of the Rust tests that were written against encoding/json of the original go-zenon:
// one name and one quoted Go string per line.
//
//go:embed documents.txt
var encodingJSONDocuments string

type profileCase struct {
	Name                    string `json:"name"`
	MaxBasePlasmaInMomentum uint64 `json:"max_base_plasma_in_momentum"`
	FusedPlasmaTarget       uint64 `json:"fused_plasma_target"`
	PowPlasmaTarget         uint64 `json:"pow_plasma_target"`
	MaxPriceChangePercent   uint8  `json:"max_price_change_percent"`
	PriceChangeDenominator  uint8  `json:"price_change_denominator"`
}

// marshalCase is what go-zenon-v1 writes for a genesis that it has read.
type marshalCase struct {
	Name       string `json:"name"`
	JSON       string `json:"json"`
	Marshalled string `json:"marshalled"`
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

	big := strings.Repeat("9", 77)
	pillar := func(name string, producer byte) string {
		return `{"Name":"` + name + `","BlockProducingAddress":"` + addr(producer) + `","RewardWithdrawAddress":"` + addr(5) + `","StakeAddress":"` + addr(5) + `","Amount":1500000000000}`
	}
	pillars := func(list ...string) map[string]string {
		return map[string]string{"PillarConfig": `{"Pillars":[` + strings.Join(list, ",") + `]}`}
	}
	account := func(address, balances string) string {
		return `{"Address":"` + address + `","BalanceList":{` + balances + `}}`
	}
	withBlocks := func(extra ...string) map[string]string {
		return map[string]string{"GenesisBlocks": list[:len(list)-1] + "," + strings.Join(extra, ",") + "]"}
	}
	// Rules that need more than one entry, or an entry the mutated document does not have.
	checkDocuments := []documentCase{
		runDocument("duplicate-producer", doc(pillars(pillar("A", 6), pillar("B", 6)))),
		runDocument("duplicate-pillar-name", doc(pillars(pillar("A", 6), pillar("A", 7)))),
		runDocument("pillar-name-quoting", doc(pillars(pillar(`a\"\\\n\u0007\u007f\u0085\u00a0\u00ad\u2028\u0301\ufffd\ud83d\ude00`, 0)))),
		runDocument("duplicate-delegation", doc(map[string]string{"PillarConfig": `{"Delegations":[{"Name":"A","Backer":"` + addr(6) + `"},{"Name":"B","Backer":"` + addr(6) + `"}]}`})),
		runDocument("duplicate-legacy", doc(map[string]string{"PillarConfig": `{"LegacyEntries":[{"KeyIdHash":"` + hash(1) + `","pillarCount":1},{"KeyIdHash":"` + hash(1) + `","pillarCount":2}]}`})),
		runDocument("duplicate-spork", doc(map[string]string{"SwapConfig": `{},"SporkConfig":{"Sporks":[{"Id":"` + hash(1) + `"},{"Id":"` + hash(1) + `"}]}`})),
		runDocument("duplicate-token", doc(map[string]string{"TokenConfig": `{"Tokens":[` + token(znn, "500") + `,` + token(znn, "500") + `]}`})),
		runDocument("duplicate-fusion", doc(map[string]string{"PlasmaConfig": `{"Fusions":[` + strings.Repeat(`{"owner":"`+addr(2)+`","id":"`+hash(1)+`","amount":1000000000,"beneficiaryAddress":"`+addr(3)+`"},`, 2)[:2*len(`{"owner":"`+addr(2)+`","id":"`+hash(1)+`","amount":1000000000,"beneficiaryAddress":"`+addr(3)+`"},`)-1] + `]}`})),
		runDocument("supply-overflow", doc(withBlocks(account(addr(6), `"`+znn+`":`+big), account(addr(7), `"`+znn+`":`+big)))),
		runDocument("fusion-overflow", doc(map[string]string{"PlasmaConfig": `{"Fusions":[` + strings.Repeat(`{"owner":"`+addr(2)+`","id":"`+hash(1)+`","amount":`+big[:69]+`00000000,"beneficiaryAddress":"`+addr(3)+`"},`, 1) + `{"owner":"` + addr(2) + `","id":"` + hash(2) + `","amount":` + big[:69] + `00000000,"beneficiaryAddress":"` + addr(3) + `"}]}`})),
		runDocument("pillar-contract-other-token", doc(map[string]string{"GenesisBlocks": `[` + account(types.PillarContract.String(), `"`+qsr+`":5`) + `,` + list[1:]})),
		runDocument("pillar-contract-holds-qsr", doc(map[string]string{"GenesisBlocks": strings.Replace(list, `"BalanceList":{}`, `"BalanceList":{"`+qsr+`":5}`, 1)})),
		runDocument("plasma-contract-holds-znn", doc(map[string]string{"GenesisBlocks": strings.Replace(list, `:2000000000}`, `:2000000000,"`+znn+`":5}`, 1)})),
		runDocument("swap-contract-holds-qsr", doc(withBlocks(account(types.SwapContract.String(), `"`+qsr+`":5`)))),
		runDocument("swap-contract-holds-other", doc(withBlocks(account(types.SwapContract.String(), `"`+types.ZenonTokenStandard{1}.String()+`":5`)))),
		runDocument("swap-contract-zero-balances", doc(withBlocks(account(types.SwapContract.String(), `"`+qsr+`":0,"`+znn+`":0`)))),
		runDocument("undeclared-token", doc(withBlocks(account(addr(6), `"`+types.ZenonTokenStandard{1}.String()+`":0`)))),
		runDocument("negative-timestamp", doc(map[string]string{"GenesisTimestampSec": "-1"})),
		runDocument("lowest-timestamp", doc(map[string]string{"GenesisTimestampSec": "-9223372036854775808"})),
	}

	open, shut := strings.Repeat("[", 63), strings.Repeat("]", 63)
	canonical := doc(nil)
	inObject := func(member string) string { return canonical[:len(canonical)-1] + "," + member + "}" }
	// Syntax, nesting and whole-document cases, which no single-value mutation reaches.
	parseDocuments := []documentCase{
		runDocument("empty", ""),
		runDocument("only-spaces", " \n"),
		runDocument("null", "null"),
		runDocument("array", "[]"),
		runDocument("number", "1"),
		runDocument("leading-zero", "01"),
		runDocument("string", `"x"`),
		runDocument("empty-object", "{}"),
		runDocument("surrounding-space", "\r\n\t "+canonical+" \n"),
		runDocument("byte-order-mark", "\ufeff"+canonical),
		runDocument("truncated", canonical[:len(canonical)-1]),
		runDocument("truncated-in-string", canonical[:20]),
		runDocument("trailing-comma", canonical[:len(canonical)-1]+",}"),
		runDocument("trailing-object", canonical+"{}"),
		runDocument("trailing-garbage", canonical+" x"),
		runDocument("trailing-brace", canonical+"}"),
		runDocument("trailing-deep", canonical+open+open+shut+shut),
		runDocument("depth-64", inObject(`"Extra":`+open+shut)),
		runDocument("depth-65", inObject(`"Extra":[`+open+shut+`]`)),
		runDocument("depth-65-unclosed", inObject(`"Extra":[`+open)),
		runDocument("depth-65-after-syntax-error", inObject(`"A":tru,"Extra":[`+open+shut+`]`)),
		runDocument("syntax-error-after-depth-65", inObject(`"Extra":[`+open+shut+`],"A":tru`)),
		runDocument("depth-in-string", inObject(`"Extra":"\"[`+open+open+`"`)),
		runDocument("control-byte-in-string", inObject("\"A\":\"\x01\"")),
		runDocument("bad-escape", inObject(`"A":"\x"`)),
		runDocument("digit-after-object", "{}1"),
		runDocument("digit-after-string", `"a"1`),
		runDocument("digit-after-true", "true1"),
		runDocument("digit-after-genesis", canonical+"1"),
		runDocument("digit-after-negative-zero", "-01"),
		runDocument("depth-65-in-place-of-a-key", open+"{{"+"}}"),
		runDocument("depth-65-after-a-key", strings.Repeat(`{"a":`, 63)+`{"k"{`+strings.Repeat("}", 64)),
		runDocument("depth-65-after-a-number", open+"[1["+shut+"]]"),
		runDocument("depth-65-in-a-literal", open+"[tr["),
		runDocument("depth-65-in-a-fraction", open+"[1.["),
		runDocument("depth-65-after-a-minus", open+"[-["),
		runDocument("lone-surrogate", doc(map[string]string{"ExtraData": `"\ud800 \ud83d\ude00 \u00e9"`})),
	}

	var encodingJSON []documentCase
	for line := range strings.Lines(encodingJSONDocuments) {
		name, quoted, _ := strings.Cut(strings.TrimSpace(line), " ")
		text, err := strconv.Unquote(quoted)
		must(err)
		c := runDocument(name, text)
		if !utf8.ValidString(text) {
			c.JSON, c.JSONHex = "", hex.EncodeToString([]byte(text))
		}
		encodingJSON = append(encodingJSON, c)
	}

	// Every section with an entry, with none, and left out.
	entries := map[string]string{
		"ExtraData":     `"a\"b\\<c>&\u2028\u0007\b\t\u007f\u00e9\ud83d\ude00\ud800"`,
		"PillarConfig":  `{"Pillars":[` + pillar("A&B", 6) + `],"Delegations":[{"Name":"A&B","Backer":"` + addr(5) + `"}],"LegacyEntries":[{"KeyIdHash":"` + hash(1) + `","pillarCount":3}]}`,
		"PlasmaConfig":  vars("25200000", "21000000", "1050000", "10", "20")["PlasmaConfig"],
		"SwapConfig":    `{"Entries":[{"keyIdHash":"` + hash(0x62) + `","znn":10,"qsr":20},{"keyIdHash":"` + hash(0x61) + `","znn":0,"qsr":` + big + `}]},"SporkConfig":{"Sporks":[{"Id":"` + hash(3) + `","Name":"<s>","Description":"d","Activated":true,"EnforcementHeight":9}]}`,
		"GenesisBlocks": `[{"Address":"` + addr(4) + `","BalanceList":{"` + znn + `":5,"` + types.ZenonTokenStandard{1}.String() + `":6,"` + qsr + `":7}},{"Address":"` + addr(3) + `","BalanceList":{}}]`,
	}
	var marshalled []marshalCase
	for _, document := range [][2]string{
		{"canonical", doc(nil)},
		{"entries", doc(entries)},
		{"no-entries", doc(map[string]string{
			"PillarConfig": `{"Pillars":[],"Delegations":[],"LegacyEntries":[]}`, "TokenConfig": `{"Tokens":[]}`,
			"PlasmaConfig": `{"Fusions":[]}`, "SwapConfig": `{"Entries":[]},"SporkConfig":{"Sporks":[]}`, "GenesisBlocks": "[]",
		})},
		{"no-sections", `{"GenesisBlocks":[]}`},
		{"no-blocks", `{"GenesisBlocks":null}`},
		{"null-sporks", `{"SporkConfig":{"Sporks":null},"GenesisBlocks":[]}`},
		{"absent-sporks", `{"SporkConfig":{},"GenesisBlocks":[]}`},
	} {
		cfg, err := genesis.ParseGenesisJSON([]byte(document[1]))
		must(err)
		raw, err := genesis.MarshalGenesisJSON(cfg)
		must(err)
		marshalled = append(marshalled, marshalCase{document[0], document[1], string(raw)})
	}
	// No document gives a name like this one: reading replaces what is not UTF-8.
	name := genesis.PillarGenesisConfig{Pillars: []*genesis.PillarGenesisInfo{{Name: "<a>&\u2028\u2029\xff<\ufffd"}}}
	raw, err := genesis.MarshalGenesisJSON(&genesis.GenesisConfig{PillarConfig: &name})
	must(err)

	marshalErrors := marshalErrors(doc(entries), znn)

	enc := json.NewEncoder(os.Stdout)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", "  ")
	must(enc.Encode(map[string]any{
		"generator":               "tools/go-v1-genesis/run.sh",
		"source":                  "github.com/0x3639/go-zenon-v1@" + os.Getenv("GO_ZENON_V1_COMMIT"),
		"profiles":                profiles,
		"marshalled":              marshalled,
		"marshalled_name":         string(raw),
		"marshal_errors":          marshalErrors,
		"embedded":                embedded,
		"variable_documents":      variableDocuments,
		"shape_documents":         shapeDocuments,
		"parse_documents":         parseDocuments,
		"check_documents":         checkDocuments,
		"encoding_json_documents": encodingJSON,
		"syntax":                  syntax(open),
		"mutations":               mutate(addr, hash, znn, qsr),
	}))
}

// marshalErrors spoils a genesis step by step, from its last entry to its first, and records what
// MarshalGenesisJSON says after each step: always something about the newest one.
func marshalErrors(document, znn string) []string {
	cfg, err := genesis.ParseGenesisJSON([]byte(document))
	must(err)
	zts, err := types.ParseZTS(znn)
	must(err)
	tooLong, err := common.FromBigInt(new(big.Int).Exp(big.NewInt(10), big.NewInt(77), nil))
	must(err)

	pillars, tokens, fusions := cfg.PillarConfig, cfg.TokenConfig, cfg.PlasmaConfig
	swaps, sporks := cfg.SwapConfig, cfg.SporkConfig
	var texts []string
	for _, spoil := range []func(){
		func() { cfg.GenesisBlocks = append(cfg.GenesisBlocks, nil) },
		func() { cfg.GenesisBlocks[0].BalanceList[zts] = tooLong },
		func() { swaps.Entries = append(swaps.Entries, nil) },
		func() { swaps.Entries[0].Qsr = tooLong },
		func() { swaps.Entries[0].Znn = tooLong },
		func() { fusions.Fusions = append(fusions.Fusions, nil) },
		func() { fusions.Fusions[0].Amount = tooLong },
		func() { tokens.Tokens = append(tokens.Tokens, nil) },
		func() { tokens.Tokens[0].MaxSupply = tooLong },
		func() { tokens.Tokens[0].TotalSupply = tooLong },
		func() { pillars.Pillars = append(pillars.Pillars, nil) },
		func() { pillars.Pillars[0].Name, pillars.Pillars[0].Amount = "\"\xff", tooLong },
		func() { pillars.LegacyPillars = append(pillars.LegacyPillars, nil) },
		func() { pillars.Delegations = append(pillars.Delegations, nil) },
		func() { sporks.Sporks = append(sporks.Sporks, nil) },
	} {
		spoil()
		_, err := genesis.MarshalGenesisJSON(cfg)
		texts = append(texts, err.Error())
	}
	return texts
}

func blocks(addr func(byte) string, znn, qsr, znnAmount string) string {
	return `[{"Address":"` + types.PillarContract.String() + `","BalanceList":{}},` +
		`{"Address":"` + types.PlasmaContract.String() + `","BalanceList":{"` + qsr + `":2000000000}},` +
		`{"Address":"` + addr(4) + `","BalanceList":{"` + znn + `":` + znnAmount + `,"` + qsr + `":1000000000}}]`
}

// syntax runs every sequence of one to four tokens, on its own and at nesting depth 63, and records
// one letter for each: "s" syntax error, "t" trailing tokens, "d" too deep, "." well-formed.
func syntax(depth63 string) map[string]any {
	tokens := []string{"{", "}", "[", "]", `"a"`, ":", ",", "0", "1", "-", ".", "tr", "true", " "}
	prefixes := []string{"", depth63}
	var outcomes strings.Builder
	for _, prefix := range prefixes {
		sequences := []string{prefix}
		for range 4 {
			var longer []string
			for _, sequence := range sequences {
				for _, token := range tokens {
					longer = append(longer, sequence+token)
				}
			}
			sequences = longer
			for _, sequence := range sequences {
				_, err := genesis.ParseGenesisJSON([]byte(sequence))
				switch message := fmt.Sprint(err); {
				case strings.HasSuffix(message, "invalid JSON syntax"):
					outcomes.WriteByte('s')
				case strings.HasSuffix(message, "trailing tokens after top-level JSON value"):
					outcomes.WriteByte('t')
				case strings.HasSuffix(message, "maximum JSON nesting depth exceeded"):
					outcomes.WriteByte('d')
				default:
					outcomes.WriteByte('.')
				}
			}
		}
	}
	return map[string]any{"tokens": tokens, "prefixes": prefixes, "outcomes": outcomes.String()}
}
