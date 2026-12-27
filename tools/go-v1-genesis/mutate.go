package main

import (
	"bytes"
	"fmt"
	"math/rand"
	"os"
	"runtime"
	"strings"
	"sync"

	"github.com/0x3639/go-zenon-v1/internal/genesis"
	"github.com/0x3639/go-zenon-v1/internal/types"
)

// mutations is every small change this program makes to one valid document that fills every
// section, with what go-zenon-v1 makes of each. A case is "start,end,text[;start,end,text]=outcome":
// bytes start..end of Document become Texts[text], and Outcomes[outcome] is the result, written
// "ok <hash> <spork address>", "parse <error>" or "check <error>".
type mutations struct {
	Document string   `json:"document"`
	Texts    []string `json:"texts"`
	Outcomes []string `json:"outcomes"`
	Cases    []string `json:"cases"`
}

type span struct{ start, end int }

type edit struct {
	span
	text int
}

// spans returns every value, key and object member end of a document without whitespace.
func spans(doc []byte) (values, keys []span, members [][2]span) {
	var value func(pos int) int
	str := func(pos int) int { return pos + 2 + bytes.IndexByte(doc[pos+1:], '"') }
	value = func(pos int) int {
		start, end := pos, pos
		switch doc[pos] {
		case '"':
			end = str(pos)
		case '{', '[':
			object := doc[pos] == '{'
			pos++
			for doc[pos] != '}' && doc[pos] != ']' {
				if doc[pos] == ',' {
					pos++
				}
				var key span
				if object {
					key = span{pos, str(pos)}
					keys = append(keys, key)
					pos = key.end + 1
				}
				valueEnd := value(pos)
				if object {
					members = append(members, [2]span{key, {pos, valueEnd}})
				}
				pos = valueEnd
			}
			end = pos + 1
		default:
			for !strings.ContainsRune(",]}", rune(doc[end])) {
				end++
			}
		}
		values = append(values, span{start, end})
		return end
	}
	value(0)
	return values, keys, members
}

func mutate(addr, hash func(byte) string, znn, qsr string) mutations {
	q := func(s string) string { return `"` + s + `"` }
	token := func(zts, supply, max string) string {
		return `{"owner":` + q(types.TokenContract.String()) + `,"tokenName":"T","tokenSymbol":"TT","tokenDomain":"zenon.network","totalSupply":` +
			supply + `,"maxSupply":` + max + `,"decimals":8,"isMintable":true,"isBurnable":true,"isUtility":false,"tokenStandard":` + q(zts) + `}`
	}
	doc := `{"ChainIdentifier":99,"ExtraData":"extra","GenesisTimestampSec":1700000000,"SporkAddress":` + q(addr(1)) +
		`,"PillarConfig":{"Pillars":[{"Name":"P1","BlockProducingAddress":` + q(addr(10)) + `,"RewardWithdrawAddress":` + q(addr(11)) +
		`,"StakeAddress":` + q(addr(12)) + `,"Amount":1500000000000,"RegistrationTime":1,"RevokeTime":0,"GiveBlockRewardPercentage":5,"GiveDelegateRewardPercentage":100,"PillarType":1}]` +
		`,"Delegations":[{"Name":"P1","Backer":` + q(addr(13)) + `},{"Name":"P1","Backer":` + q(addr(14)) + `}]` +
		`,"LegacyEntries":[{"keyIdHash":` + q(hash(0x31)) + `,"pillarCount":4}]}` +
		`,"TokenConfig":{"Tokens":[` + token(znn, "1500000000500", "1500000000500") + `,` + token(qsr, "3000000000", "4000000000") + `]}` +
		`,"PlasmaConfig":{"Fusions":[{"owner":` + q(addr(2)) + `,"id":` + q(hash(0x21)) + `,"amount":2000000000,"withdrawHeight":7,"beneficiaryAddress":` + q(addr(3)) + `}]` +
		`,"Variables":{"MaxBasePlasmaInMomentum":210000,"FusedPlasmaTarget":100000,"PowPlasmaTarget":50000,"MaxPriceChangePercent":10,"PriceChangeDenominator":20}}` +
		`,"SwapConfig":{"Entries":[{"keyIdHash":` + q(hash(0x61)) + `,"znn":999,"qsr":888}]}` +
		`,"SporkConfig":{"Sporks":[{"Id":` + q(hash(0x41)) + `,"Name":"S","Description":"D","Activated":true,"EnforcementHeight":5},{"Id":` + q(hash(0x42)) + `,"Name":"S2"}]}` +
		`,"GenesisBlocks":{"Blocks":[{"Address":` + q(types.PillarContract.String()) + `,"BalanceList":{` + q(znn) + `:1500000000000}},` +
		`{"Address":` + q(types.PlasmaContract.String()) + `,"BalanceList":{` + q(qsr) + `:2000000000}},` +
		`{"Address":` + q(addr(4)) + `,"BalanceList":{` + q(znn) + `:500,` + q(qsr) + `:1000000000}}]}}`

	out := mutations{Document: doc}
	textIndex, outcomeIndex := map[string]int{}, map[string]int{}
	index := func(m map[string]int, list *[]string, s string) int {
		i, ok := m[s]
		if !ok {
			i = len(*list)
			m[s] = i
			*list = append(*list, s)
		}
		return i
	}
	result := func(doc string) string {
		cfg, err := genesis.ParseGenesisJSON([]byte(doc))
		if err != nil {
			return "parse " + err.Error()
		}
		o := run(cfg)
		if o.ErrorStage != "" {
			return "check " + o.Error
		}
		return "ok " + o.GenesisHash + " " + o.SporkAddress
	}
	apply := func(edits []edit) string {
		mutated, last := "", 0
		for _, e := range edits {
			mutated += doc[last:e.start] + out.Texts[e.text]
			last = e.end
		}
		return mutated + doc[last:]
	}

	values, keys, members := spans([]byte(doc))
	var single []edit
	for _, v := range values {
		for _, text := range []string{
			"null", "true", "0", "7", "256", "-1", "-0", "1.5", "1e3", "18446744073709551616",
			strings.Repeat("9", 77), "1" + strings.Repeat("0", 77), `""`, `"7"`, `"-7"`, `"+7"`, `"a\n<\u2028\u00e9"`,
			"[]", "{}", "[null]", `{"a":[1]}`, q(addr(0)), q(addr(4)), q(hash(0)), q(hash(0x21)),
			q(types.ZeroTokenStandard.String()), q(qsr), q(strings.ToUpper(addr(2))), q(addr(2)[:39] + "q"),
			q("Z" + addr(2)[1:]), q(types.PlasmaContract.String()), q(types.SwapContract.String()), "1500000000000",
		} {
			single = append(single, edit{v, index(textIndex, &out.Texts, text)})
		}
	}
	for _, k := range keys {
		name := doc[k.start+1 : k.end-1]
		for _, text := range []string{
			q("other"), q(strings.ToUpper(name)), q(strings.ReplaceAll(strings.ReplaceAll(name, "s", "\u017f"), "k", "\u212a")),
			q(znn), q(hash(0x21)),
		} {
			single = append(single, edit{k, index(textIndex, &out.Texts, text)})
		}
	}
	for _, m := range members {
		key, value := doc[m[0].start:m[0].end], doc[m[1].start:m[1].end]
		at := span{m[1].end, m[1].end}
		for _, text := range []string{"null", "[]", "{}", "[{}]", "[{},{}]", "[null]", "1", value} {
			single = append(single, edit{at, index(textIndex, &out.Texts, ","+key+":"+text)})
		}
	}
	var all [][]edit
	for _, e := range single {
		all = append(all, []edit{e})
	}
	// Pairs, for the order in which problems are reported.
	rng := rand.New(rand.NewSource(149))
	for n := 0; n < 3000; {
		a, b := single[rng.Intn(len(single))], single[rng.Intn(len(single))]
		if a.end <= b.start && a.start != b.start {
			all = append(all, []edit{a, b})
			n++
		}
	}
	results := make([]string, len(all))
	var wg sync.WaitGroup
	for worker := range runtime.NumCPU() {
		wg.Go(func() {
			for n := worker; n < len(all); n += runtime.NumCPU() {
				mutated := apply(all[n])
				results[n] = result(mutated)
				// Some errors name whichever map entry Go happens to visit first.
				for range 40 {
					if result(mutated) != results[n] {
						results[n] = ""
						break
					}
				}
			}
		})
	}
	wg.Wait()
	skipped := 0
	for n, edits := range all {
		if results[n] == "" {
			skipped++
			continue
		}
		var spec []string
		for _, e := range edits {
			spec = append(spec, fmt.Sprintf("%d,%d,%d", e.start, e.end, e.text))
		}
		out.Cases = append(out.Cases, fmt.Sprintf("%s=%d", strings.Join(spec, ";"), index(outcomeIndex, &out.Outcomes, results[n])))
	}
	fmt.Fprintf(os.Stderr, "mutations: %d cases, %d texts, %d outcomes, %d skipped\n",
		len(out.Cases), len(out.Texts), len(out.Outcomes), skipped)
	return out
}
