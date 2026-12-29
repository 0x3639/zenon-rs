package rpc_test

import (
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/storage"
)

func init() {
	vecResults["params"] = vecParams
	vecResults["ranges"] = vecRanges
}

// vecArgs names the kind of each argument of every method that takes any. vecParams checks the
// list against the registered methods.
var vecArgs = map[string]string{
	"embedded.accelerator.getAll":                                              "u32 u32",
	"embedded.accelerator.getPhaseById":                                        "hash",
	"embedded.accelerator.getPillarVotes":                                      "string hashes",
	"embedded.accelerator.getProjectById":                                      "hash",
	"embedded.accelerator.getVoteBreakdown":                                    "hash",
	"embedded.bridge.getAllNetworks":                                           "u32 u32",
	"embedded.bridge.getAllUnsignedWrapTokenRequests":                          "u32 u32",
	"embedded.bridge.getAllUnwrapTokenRequests":                                "u32 u32",
	"embedded.bridge.getAllUnwrapTokenRequestsByToAddress":                     "string u32 u32",
	"embedded.bridge.getAllWrapTokenRequests":                                  "u32 u32",
	"embedded.bridge.getAllWrapTokenRequestsByToAddress":                       "string u32 u32",
	"embedded.bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId": "string u32 u32 u32 u32",
	"embedded.bridge.getFeeTokenPair":                                          "zts",
	"embedded.bridge.getNetworkInfo":                                           "u32 u32",
	"embedded.bridge.getUnwrapTokenRequestByHashAndLog":                        "hash u32",
	"embedded.bridge.getWrapTokenRequestById":                                  "hash",
	"embedded.htlc.getById":                                                    "hash",
	"embedded.htlc.getProxyUnlockStatus":                                       "address",
	"embedded.liquidity.getFrontierRewardByPage":                               "address u32 u32",
	"embedded.liquidity.getLiquidityStakeEntriesByAddress":                     "address u32 u32",
	"embedded.liquidity.getUncollectedReward":                                  "address",
	"embedded.pillar.checkNameAvailability":                                    "string",
	"embedded.pillar.getAll":                                                   "u32 u32",
	"embedded.pillar.getByName":                                                "string",
	"embedded.pillar.getByOwner":                                               "address",
	"embedded.pillar.getDelegatedPillar":                                       "address",
	"embedded.pillar.getDepositedQsr":                                          "address",
	"embedded.pillar.getFrontierRewardByPage":                                  "address u32 u32",
	"embedded.pillar.getPillarEpochHistory":                                    "string u32 u32",
	"embedded.pillar.getPillarsHistoryByEpoch":                                 "u64 u32 u32",
	"embedded.pillar.getUncollectedReward":                                     "address",
	"embedded.plasma.get":                                                      "address",
	"embedded.plasma.getEntriesByAddress":                                      "address u32 u32",
	"embedded.plasma.getRequiredPoWForAccountBlock":                            "pow",
	"embedded.ptlc.getById":                                                    "hash",
	"embedded.ptlc.getReclaimLockById":                                         "hash",
	"embedded.sentinel.getAllActive":                                           "u32 u32",
	"embedded.sentinel.getByOwner":                                             "address",
	"embedded.sentinel.getDepositedQsr":                                        "address",
	"embedded.sentinel.getFrontierRewardByPage":                                "address u32 u32",
	"embedded.sentinel.getUncollectedReward":                                   "address",
	"embedded.spork.getAll":                                                    "u32 u32",
	"embedded.stake.getEntriesByAddress":                                       "address u32 u32",
	"embedded.stake.getFrontierRewardByPage":                                   "address u32 u32",
	"embedded.stake.getUncollectedReward":                                      "address",
	"embedded.swap.getAssetsByKeyIdHash":                                       "hash",
	"embedded.token.getAll":                                                    "u32 u32",
	"embedded.token.getByOwner":                                                "address u32 u32",
	"embedded.token.getByZts":                                                  "zts",
	"ledger.getAccountBlockByHash":                                             "hash",
	"ledger.getAccountBlocksByHeight":                                          "address height u64",
	"ledger.getAccountBlocksByPage":                                            "address u32 u32",
	"ledger.getAccountInfoByAddress":                                           "address",
	"ledger.getDetailedMomentumsByHeight":                                      "height u64",
	"ledger.getFrontierAccountBlock":                                           "address",
	"ledger.getMomentumBeforeTime":                                             "i64",
	"ledger.getMomentumByHash":                                                 "hash",
	"ledger.getMomentumsByHeight":                                              "height u64",
	"ledger.getMomentumsByPage":                                                "u32 u32",
	"ledger.getUnconfirmedBlocksByAddress":                                     "address u32 u32",
	"ledger.getUnreceivedBlocksByAddress":                                      "address u32 u32",
	"ledger.publishRawTransaction":                                             "block",
	"ledger.unsubscribe":                                                       "string",
}

// vecParams refuses parameters in every way a method can: the shape of params, the number of
// arguments, and values of another kind or outside their type's range.
func vecParams(t *testing.T) *vecScenario {
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	a, h := makeKey(98).addr.String(), makeHash(1).String()
	q := func(s string) string { return fmt.Sprintf("%q", s) }

	good := map[string]string{
		"address": q(a), "hash": q(h), "zts": q(vecToken.String()), "string": `"Alpha"`, "hashes": "[" + q(h) + "]",
		"u32": "1", "u64": "1", "height": "1", "i64": "1",
	}
	// Two values of the wrong kind for every argument of every method...
	bad := map[string][]string{
		"address": {`5`, `"z1q"`}, "hash": {`{}`, `"zz"`}, "zts": {`true`, `"zts1"`}, "string": {`5`, `[]`},
		"hashes": {`"x"`, `{}`}, "u32": {`"1"`, `4294967296`}, "u64": {`"1"`, `-1`}, "height": {`{}`, `1.0`},
		"i64": {`[]`, `1e3`}, "pow": {`5`, `[]`}, "block": {`5`, `"x"`},
	}
	// ...and all of these for one method of each kind.
	numbers := []string{`"1"`, `""`, `{}`, `[]`, `[1]`, `true`, `false`, `-1`, `-0`, `1.0`, `1.5`, `0.5`, `1e2`, `1E-2`, `4294967295`, `4294967296`,
		`9223372036854775807`, `9223372036854775808`, `-9223372036854775808`, `-9223372036854775809`, `18446744073709551615`,
		`18446744073709551616`, strings.Repeat("9", 120), strings.Repeat("9", 121), strings.Repeat("9", 122), `-` + strings.Repeat("1", 5000), ` 7 `, `null`}
	text := []string{`5`, `-1.5`, `{"a":1}`, `[1]`, `true`, `false`, `null`, `""`, `" "`}
	flip := func(s string) string { // a character of the checksum
		last := s[len(s)-1]
		if last == 'q' {
			return s[:len(s)-1] + "p"
		}
		return s[:len(s)-1] + "q"
	}
	bech := func(s, other string) []string {
		return slices.Concat(text, []string{q(flip(s)), q(strings.ToUpper(s)), q(s[:len(s)-1]), q(s + "q"), q(" " + s), q(other), q("x"), q("1"),
			q(s[:1] + "b" + s[2:]), `"\u007a1q"`, q(s[:len(s)-3] + "é" + s[len(s)-1:]), q(strings.Repeat("z", 4000))})
	}
	all := []struct {
		method, kind string
		values       []string
	}{
		{"embedded.pillar.getPillarsHistoryByEpoch", "u64", numbers},
		{"embedded.pillar.getAll", "u32", numbers},
		{"ledger.getMomentumBeforeTime", "i64", numbers},
		{"embedded.pillar.checkNameAvailability", "string", slices.Concat(text, []string{`"\u0041lpha"`, `"\ud800"`, `"<a>"`})},
		{"embedded.plasma.get", "address", bech(a, vecToken.String())},
		{"embedded.token.getByZts", "zts", bech(vecToken.String(), a)},
		{"ledger.getMomentumByHash", "hash", slices.Concat(text, []string{q(h[1:]), q(h + "0"), q("0x" + h), q("0x" + h[2:]), q(strings.ToUpper(h)),
			q(strings.Repeat("z", 64)), q(h[:63] + "g"), `"\u0030` + h[1:] + `"`, q(strings.Repeat("é", 32))})},
		{"embedded.plasma.getRequiredPoWForAccountBlock", "pow", []string{`null`, `{}`, `5`, `"x"`, `[]`, `true`,
			`{"address":5}`, `{"address":null}`, `{"address":""}`, `{"address":"z1q"}`, `{"address":{"a":1},"blockType":"2"}`,
			`{"address":` + q(a) + `,"blockType":2}`, `{"address":` + q(a) + `,"blockType":2,"toAddress":null}`,
			`{"address":` + q(a) + `,"blockType":2,"toAddress":""}`, `{"address":` + q(a) + `,"blockType":2,"toAddress":"z1q"}`,
			`{"address":` + q(a) + `,"blockType":2,"toAddress":[]}`, `{"address":` + q(a) + `,"blockType":3,"toAddress":"z1q"}`,
			`{"address":` + q(a) + `,"blockType":-1}`, `{"address":` + q(a) + `,"blockType":"2"}`, `{"address":` + q(a) + `,"blockType":18446744073709551616}`,
			`{"address":` + q(a) + `,"blockType":1.5}`, `{"address":` + q(a) + `,"blockType":9}`, `{"address":` + q(a) + `,"blockType":0}`,
			`{"address":` + q(a) + `,"blockType":4}`, `{"address":` + q(a) + `,"blockType":null}`,
			`{"address":` + q(a) + `,"blockType":3,"data":"!!"}`, `{"address":` + q(a) + `,"blockType":3,"data":"AA=="}`,
			`{"address":` + q(a) + `,"blockType":3,"data":"AA"}`, `{"address":` + q(a) + `,"blockType":3,"data":"A\nA=="}`,
			`{"address":` + q(a) + `,"blockType":3,"data":5}`, `{"address":` + q(a) + `,"blockType":3,"data":[1,2]}`,
			`{"address":` + q(a) + `,"blockType":3,"data":[1,256]}`, `{"address":` + q(a) + `,"blockType":3,"data":null}`,
			`{"address":5,"data":"!!"}`, `{"address":"z1q","blockType":2,"toAddress":"z1q"}`, `{"ADDRESS":` + q(a) + `,"BlockType":3}`,
			`{"address":` + q(a) + `,"address":5,"blockType":3}`, `{"address":` + q(a) + `,"blockType":3,"blocktype":2}`,
			`{"address":` + q(a) + `,"blockType":3,"unknown":[{}]}`,
		}},
	}

	methods := e.dispatcher().MethodNames()
	call := func(method, params string) { e.envelope(method, `,"params":`+params) }
	for _, method := range methods {
		kinds := strings.Fields(vecArgs[method])
		call(method, "[0,0,0,0,0,0]")
		call(method, "{}")
		if strings.HasSuffix(method, "ubscribe") {
			call(method, `["momentums"]`) // refused over HTTP
		}
		if len(kinds) == 0 {
			if method != "ledger.subscribe" && method != "stats.osInfo" {
				call(method, "null")
				e.envelope(method, "")
				if !strings.Contains(e.lastResponse(), `"result"`) && method != "stats.runtimeInfo" {
					t.Fatalf("%s takes arguments: %s", method, e.lastResponse())
				}
			}
			continue
		}
		args := make([]string, len(kinds))
		for i, kind := range kinds {
			if args[i] = good[kind]; args[i] == "" {
				args[i] = "null"
			}
		}
		// Too few and too many arguments.
		call(method, "null")
		for n := range len(args) {
			call(method, "["+strings.Join(args[:n], ",")+"]")
		}
		call(method, "["+strings.Join(append(slices.Clone(args), "0"), ",")+"]")
		for i, kind := range kinds {
			for _, value := range bad[kind] {
				with := slices.Clone(args)
				with[i] = value
				call(method, "["+strings.Join(with, ",")+"]")
			}
		}
		// Several refusals at once show the order of the checks.
		wrong := make([]string, len(kinds))
		for i, kind := range kinds {
			wrong[i] = bad[kind][len(kinds)%2]
		}
		call(method, "["+strings.Join(wrong, " , ")+"]")
		for _, set := range all {
			if set.method != method {
				continue
			}
			i := slices.Index(kinds, set.kind)
			for _, value := range set.values {
				with := slices.Clone(args)
				with[i] = value
				call(method, "["+strings.Join(with, ",")+"]")
			}
		}
	}

	// The shape of params, and refusals that must not depend on how much follows.
	for _, params := range []string{`"x"`, `7`, `true`, ` [ ] `, `[]`, ` null `, `[null]`, `[null,null]`, `[ 1 , 2 ]`, "\n[\t1\r,2]", `[[],{}]`, `["]",2]`,
		`[{"a":["]"]},2]`, `[1,2,3]`, "[" + strings.Repeat("0,", 5000) + "0]", "[1,2," + strings.Repeat("[", 9000) + strings.Repeat("]", 9000) + "]"} {
		call("embedded.pillar.getAll", params)
	}

	// Lists of hashes: the entries are counted before any is decoded, the name is checked first.
	list := func(n int, elem, first string) string {
		return "[" + first + strings.Repeat(elem+",", n-1) + elem + "]"
	}
	escaped := ""
	for _, c := range h {
		escaped += fmt.Sprintf(`\u%04X`, c)
	}
	for _, hashes := range []string{`null`, `[]`, ` [ ] `, `[null]`, `[null , null]`, "[" + q(h) + ",null]", "[" + q(strings.ToUpper(h)) + "]",
		`["` + escaped + `"]`, "[ \n\"" + escaped + "\"\t, null ]", `["` + escaped + `0"]`, `[null,"` + escaped + `g"]`, `["` + strings.Repeat("0", 1000) + `",5]`,
		`[5,"` + strings.Repeat("0", 1000) + `"]`, `[null,null,"zz",7]`, `[1]`, `[-1.5e3]`, `[true]`, `[{}]`, `[[]]`, `[null,5]`, `"abc"`, q(h), `5`, `-0.5`, `false`,
		`{"a":[1,2]}`, `["0x` + h + `"]`, `["` + strings.Repeat("g", 64) + `"]`, `["a,b]\"[,{"]`, list(1024, "null", ""), list(1025, "null", ""), list(1024, "null", `"zz",`),
		list(1023, "null", `"zz",`), list(1025, "0", ""), list(1024, "0", ""), list(1025, `[{"a":[",]"]}]`, ""), list(4096, `"\",[{\\"`, ""), list(5000, "7", "")} {
		call("embedded.accelerator.getPillarVotes", `["Alpha",`+hashes+`]`)
	}
	long := q(strings.Repeat("p", 41))
	for _, params := range []string{"[" + long + `,["zz"]]`, "[" + long + "," + list(1025, "null", "") + "]", "[" + long + ",5]", "[5," + list(1025, "null", "") + "]",
		"[" + q(strings.Repeat("p", 40)) + ",[]]", "[" + q(strings.Repeat("é", 20)) + ",[]]", "[" + q(strings.Repeat("é", 20)+"p") + ",[]]"} {
		call("embedded.accelerator.getPillarVotes", params)
	}

	// Names of methods that do not exist, short and long.
	for _, name := range []string{"foo", "foo.bar", "ledger", "ledger.", ".", "..", "ledger.getfrontiermomentum", "Ledger.getFrontierMomentum", "rpc.modules ",
		"<a>&\"\\\n\u2028\ufffd", strings.Repeat("m", 128), strings.Repeat("m", 129), strings.Repeat("é", 64), "a" + strings.Repeat("é", 64),
		"a" + strings.Repeat("€", 50), strings.Repeat("😀", 33), strings.Repeat("a", 127) + "é", strings.Repeat("a", 125) + "é€", strings.Repeat("<", 5000)} {
		e.envelope(name, "")
	}
	e.raw([]byte("{\"id\":1,\"method\":\"" + strings.Repeat("\xff", 100) + "\"}"))
	e.raw([]byte("{\"id\":1,\"method\":\"\xff\xc3(\xed\xa0\x80\"}"))
	return e.out
}

// vecRanges asks for pages and heights around the limits, and for several faults at once.
func vecRanges(t *testing.T) *vecScenario {
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	good := map[string]string{"address": fmt.Sprintf("%q", makeKey(98).addr), "string": `"Alpha"`, "u32": "1", "u64": "1", "height": "1"}
	long := fmt.Sprintf("%q", strings.Repeat("p", 41))
	for _, method := range e.dispatcher().MethodNames() {
		kinds := strings.Fields(vecArgs[method])
		if len(kinds) < 2 || !strings.HasPrefix(kinds[len(kinds)-1], "u") {
			continue
		}
		head := make([]string, len(kinds))
		for i, kind := range kinds {
			if head[i] = good[kind]; head[i] == "" {
				head[i] = "null"
			}
		}
		call := func(values ...string) {
			args := slices.Clone(head)
			copy(args[len(args)-len(values):], values)
			e.envelope(method, `,"params":[`+strings.Join(args, ",")+`]`)
		}
		if kinds[len(kinds)-2] == "height" {
			for _, height := range []string{"0", "1", "2", "18446744073709551615"} {
				for _, count := range []string{"0", "1", "1024", "1025", "18446744073709551615"} {
					call(height, count)
				}
			}
			continue
		}
		for _, size := range []string{"0", "1", "50", "51", "1024", "1025", "4294967295"} {
			call("0", size)
			call("4294967295", size)
		}
		if method == "ledger.getUnreceivedBlocksByAddress" {
			for _, page := range [][2]string{{"199", "50"}, {"200", "50"}, {"9999", "1"}, {"10000", "1"}, {"10000", "0"}, {"10000", "51"}, {"85899346", "50"}} {
				call(page[0], page[1])
			}
		}
		if kinds[0] == "string" {
			for _, size := range []string{"1", "1025"} { // a name that is too long as well
				args := slices.Clone(head)
				args[0], args[len(args)-1] = long, size
				e.envelope(method, `,"params":[`+strings.Join(args, ",")+`]`)
			}
		}
	}
	for _, method := range []string{"embedded.pillar.getByName", "embedded.pillar.checkNameAvailability"} {
		e.envelope(method, `,"params":[`+long+`]`)
	}
	for _, ts := range []string{"-9223372036854775808", "-1", "0", "1", "253402300800", "9223371974719179007", "9223371974719179008", "9223372036854775807"} {
		e.envelope("ledger.getMomentumBeforeTime", `,"params":[`+ts+`]`)
	}
	return e.out
}

// envelope records a call of method with rest, raw members, after it.
func (e *vecEnv) envelope(method, rest string) {
	name, err := json.Marshal(method)
	vecOK(e.t, err)
	e.raw([]byte(fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":%s%s}`, len(e.out.Cases)+1, name, rest)))
}

func (e *vecEnv) lastResponse() string { return e.out.Cases[len(e.out.Cases)-1].Response }
