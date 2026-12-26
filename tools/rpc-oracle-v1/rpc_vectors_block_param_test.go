package rpc

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"unicode/utf8"
)

// vecBlockParam is one ledger.publishRawTransaction parameter and what go-zenon-v1 reads from it:
// the block as protobuf and whether its amount was negative, or the error.
type vecBlockParam struct {
	Param    string `json:"param,omitempty"`
	ParamHex string `json:"param_hex,omitempty"`
	Block    string `json:"block,omitempty"`
	Negative bool   `json:"negative,omitempty"`
	Code     int    `json:"code,omitempty"`
	Message  string `json:"message,omitempty"`
}

// vecBlockMembers has, for each member of a block, values of the right kind and values that only
// Go's decoder rules decide: wrong kinds, numbers that do not fit, null, and malformed text.
func vecBlockMembers() []string {
	kinds := []string{`null`, `true`, `false`, `0`, `7`, `-1`, `1.0`, `1e2`, `18446744073709551615`, `18446744073709551616`, strings.Repeat("9", 200),
		`""`, `"x"`, `"5"`, `[]`, `[1]`, `[null]`, `[1,300,"x"]`, `{}`, `{"hash":5}`, "\"\xff\"", `"\ud800"`, `"<&>"`}
	hash, addr, zts := `"{{hash}}"`, `"{{addr}}"`, `"{{zts}}"`
	extra := map[string][]string{
		"hash": {hash, `"` + strings.Repeat("AB", 32) + `"`, `"0x` + strings.Repeat("ab", 32) + `"`, `"` + strings.Repeat("zz", 32) + `"`, `"` + strings.Repeat("ab", 31) + `"`, `"\u0061` + strings.Repeat("b", 63) + `"`},
		"address": {addr, `"Z1QXEMDEDDEDXPYLLARXXXXXXXXXXXXXXXSY3FMG"`, `"z1Qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg"`, zts, `"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmq"`,
			`"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmb"`, `"1qqqqqqqq"`, `"zqqqqqqqqq"`, `"z1qqqqqqq qq"`, `"` + strings.Repeat("q", 91) + `"`, `"z1qqqqqq"`, `"z1qqqqqqqqqqqqqqqqqqqqqq"`},
		"tokenStandard": {zts, addr, `"zts1znnxxxxxxxxxxxxx9z4ulq"`, `"zts1"`},
		"amount": {`"0"`, `"-0"`, `"-"`, `"+"`, `"+5"`, `"-5"`, `"--5"`, `"1.5"`, `" 5"`, `"0x5"`, `"1e3"`, `"\u0035"`, `"007"`,
			`"` + strings.Repeat("9", 77) + `"`, `"` + strings.Repeat("9", 78) + `"`, `"-` + strings.Repeat("9", 77) + `"`, `"-` + strings.Repeat("9", 78) + `"`,
			`"+` + strings.Repeat("9", 76) + `"`, `"+` + strings.Repeat("9", 77) + `"`, `"` + strings.Repeat("0", 78) + `"`, `"` + strings.Repeat("x", 78) + `"`},
		"data": {`"AAEC"`, `"AAE="`, `"AA=="`, `"AB=="`, `"A"`, `"AA"`, `"AAA"`, `"AA="`, `"=AAA"`, `"A=AA"`, `"AA=A"`, `"AA=="`, `"AA==AA=="`, `"AAEC!"`, `"AA\r\nEC"`, `"AA=\n="`,
			`"AA=\nA"`, `"AAA=\n"`, `"AAA=\nA"`, `"A\n"`, `"\n"`, `"-_-_"`, `"AAECé"`, `"AA\n=\n"`, `[1,2,255]`, `[256]`, `[-1]`, `[1,"x",300]`, `[1,[2]]`, `[1.5]`, `[true]`},
		"nonce":                {`"0102030405060708"`, `"01020304050607zz"`, `"01020304050607080"`, `"0X02030405060708"`},
		"momentumAcknowledged": {`{"hash":` + hash + `,"height":5}`, `{"HASH":` + hash + `,"Height":5,"height":null}`, `{"height":"x","hash":"zz"}`, `{"hash":"zz","height":"x"}`, `{"height":-1}`, `{"height":{}}`, `{"hash":[]}`, `{"other":[1,{"height":"x"}]}`},
		"descendantBlocks":     {`[{"version":1,"hash":7}]`, `[{"momentumAcknowledged":{"height":"x"}}]`},
	}
	extra["previousHash"], extra["fromBlockHash"], extra["changesHash"] = extra["hash"][:2], extra["hash"][3:4], extra["hash"][4:5]
	extra["toAddress"], extra["publicKey"], extra["signature"] = extra["address"][:4], extra["data"], extra["data"][:12]
	members := []string{"version", "chainIdentifier", "blockType", "hash", "previousHash", "height", "momentumAcknowledged", "address", "toAddress", "amount",
		"tokenStandard", "fromBlockHash", "descendantBlocks", "data", "fusedPlasma", "difficulty", "nonce", "basePlasma", "usedPlasma", "totalPlasma", "changesHash",
		"publicKey", "signature", "token", "confirmationDetail", "pairedAccountBlock", "nosuchmember"}
	var out []string
	for _, m := range members {
		for _, v := range append(append([]string(nil), kinds...), extra[m]...) {
			out = append(out, fmt.Sprintf(`{"%s":%s}`, m, v))
		}
	}
	return out
}

// vecBlockCombos exercises precedence, repeated members and the block's derived values.
var vecBlockCombos = []string{
	`{}`, ` { } `,
	`{"version":1,"version":null}`, `{"version":1,"version":2}`, `{"version":"x","version":2}`, `{"version":1,"VERSION":2}`, `{"VERSION":2,"version":1}`,
	`{"hash":"{{hash}}","hash":null}`, `{"address":"{{addr}}","address":null}`, `{"tokenStandard":"{{zts}}","tokenStandard":null}`,
	`{"amount":"5","amount":null}`, `{"amount":"-5","amount":null}`, `{"amount":"-5","amount":"5"}`, `{"amount":"5","amount":"x"}`, `{"amount":5,"amount":"1"}`, `{"amount":"1","amount":5}`,
	`{"data":"AAEC","data":null}`, `{"data":"AAEC","data":""}`, `{"data":"AAEC","data":[]}`, `{"data":"!","data":"AAEC"}`, `{"publicKey":"AAEC","publicKey":null}`,
	`{"nonce":"0102030405060708","nonce":null}`, `{"nonce":"0102030405060708","nonce":""}`, `{"nonce":"0102030405060708","nonce":"zz"}`,
	`{"momentumAcknowledged":{"hash":"{{hash}}"},"momentumAcknowledged":{"height":5}}`,
	`{"momentumAcknowledged":{"hash":"{{hash}}","height":5},"momentumAcknowledged":null}`,
	`{"momentumAcknowledged":{"height":5},"momentumAcknowledged":null,"momentumAcknowledged":{"hash":"{{hash}}"}}`,
	`{"usedPlasma":3,"totalPlasma":9}`, `{"usedPlasma":0,"totalPlasma":9}`, `{"totalPlasma":9}`, `{"usedPlasma":3}`,
	`{"version":"x","hash":"zz"}`, `{"hash":"zz","version":"x"}`, `{"version":"x","height":-1}`, `{"height":-1,"version":"x"}`,
	`{"version":"x","data":"!"}`, `{"version":"x","hash":5}`, `{"version":"x","momentumAcknowledged":{"hash":"zz"}}`,
	`{"momentumAcknowledged":{"height":"x"},"version":"y"}`, `{"momentumAcknowledged":{"height":"x","height":"y"},"version":"y"}`,
	`{"token":{"totalSupply":5},"confirmationDetail":{"numConfirmations":"x"},"pairedAccountBlock":{"version":"x","descendantBlocks":[null]},"version":1}`,
	`{"pairedAccountBlock":{"pairedAccountBlock":{"pairedAccountBlock":7}},"version":1}`,
	`{"version":1,"descendantBlocks":[{"version":2,"descendantBlocks":null},[1]]}`, `{"version":1,"descendantBlocks":[{"version":2,"descendantBlocks":7},[{"version":3}]]}`,
	`{"descendantBlocks":[{"version":2,"descendantBlocks":null},[[1]]],"descendantBlocks":[{"version":4,"descendantBlocks":[{"version":5}]}]}`,
	`{"descendantBlocks":null,"data":[1],"descendantBlocks":[{"version":2}]}`, `{"descendantBlocks":null,"Data":[1,2],"height":3}`,
	`{"version":1,"` + strings.ReplaceAll(`descendantBlocks`, `s`, `ſ`) + `":[{"version":2}]}`, `{"version":1,"` + vecEscaped(`DESCENDANTblocks`) + `":[{"version":2}]}`,
	`{"version":1,"` + vecEscaped(`descendantBlocks`) + `x":[{"version":2}]}`, `{"version":1,"escendantBlocks":[{"version":2}]}`,
	`{"version":1,}`, `{"version":01}`, `{"version":1 "height":2}`, `{version:1}`, `{"a":"` + "\x01" + `"}`, `{"a":"\x"}`, `{"a":tru}`, `nul`, `nulll`, `[1`, `1 2`,
	"\xef\xbb\xbf{}", `{"a":1e}`, `{"a":-}`, `{"a":1.}`, `{"a":"\u12g4"}`, `{"a":"` + "\xff" + `"}`, "{\"\xff\":1}",
}

// vecEscaped writes every letter of an ASCII name as \uXXXX, the longest form of a member's name.
func vecEscaped(name string) string {
	var out strings.Builder
	for _, c := range name {
		fmt.Fprintf(&out, `\u%04x`, c)
	}
	return out.String()
}

func vecBlockParams() []string {
	raws := append(vecBlockMembers(), vecBlockCombos...)
	for _, tc := range descendantParityCases {
		raws = append(raws, tc.raw)
	}
	for i, raw := range raws {
		raws[i] = descFixture.Replace(raw)
	}
	g := &descGen{r: rand.New(rand.NewPCG(96, 198))}
	for n := 0; n < 150; {
		if doc := string(g.document()); len(doc) < 4096 {
			raws, n = append(raws, doc), n+1
		}
	}
	return append(raws, vecDescendantForms()...)
}

// vecDescendantForms has the values of nonce, amount, data, public key and signature on which the
// parser differs from the JSON of a block elsewhere, in a child, beside one and below one.
func vecDescendantForms() []string {
	numbers := []string{`[]`, `[0,1,2]`, `[null]`, `[1,null,2]`, `[256]`, `[-1]`, `[1.5]`, `["a"]`, `[[1]]`, `""`, `null`, `"AAEC"`, `"!!"`, `7`}
	forms := map[string][]string{
		"nonce":     {`""`, `"zz"`, `"0102"`, `"01020304050607zz"`, `"0102030405060708"`, `null`, `7`, `[1]`, `"zz","nonce":"0102030405060708"`, `"0102030405060708","nonce":"zz"`, `"0102030405060708","nonce":null`},
		"data":      append([]string{`[1],"data":"AAEC"`, `"AAEC","data":[1]`, `[1],"data":null`, `[256],"data":[1]`}, numbers...),
		"publicKey": numbers, "signature": numbers,
		"amount": {`""`, `"abc"`, `"-1"`, `"-0"`, `"-abc"`, `"1.5"`, `"+5"`, `null`, `5`, `[1]`, `"-1","amount":"5"`, `"5","amount":"-1"`, `"5","amount":"abc"`, `"5","amount":null`, `5,"amount":"5"`, `"-` + strings.Repeat("9", 77) + `"`, `"` + strings.Repeat("9", 78) + `"`},
	}
	var out []string
	for _, member := range []string{"nonce", "data", "publicKey", "signature", "amount"} {
		for _, value := range forms[member] {
			block := fmt.Sprintf(`{"version":2,"%s":%s}`, member, value)
			out = append(out,
				`{"version":1,"descendantBlocks":[`+block+`]}`,
				`{"version":1,"descendantBlocks":[{"version":3},`+block+`]}`,
				`{"version":1,"descendantBlocks":[{"version":3,"descendantBlocks":[`+block+`]}]}`)
		}
	}
	return out
}

func TestWriteRPCBlockParamVectors(t *testing.T) {
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	params := []vecBlockParam{}
	for _, raw := range vecBlockParams() {
		p := vecBlockParam{Param: raw}
		if !utf8.ValidString(raw) {
			p.Param, p.ParamHex = "", hex.EncodeToString([]byte(raw))
		}
		blk, negative, err := parseIncomingAccountBlockJSON([]byte(raw))
		var re *RPCError
		switch {
		case err == nil:
			proto, pErr := blk.SerializeProto()
			if pErr != nil {
				t.Fatal(pErr)
			}
			p.Block, p.Negative = hex.EncodeToString(proto), negative
		case errors.As(err, &re):
			p.Code, p.Message = re.Code, re.Message
		default:
			t.Fatalf("%q: %v is no RPC error", raw, err)
		}
		if !utf8.ValidString(p.Message) {
			t.Fatalf("%q: message %q is not UTF-8", raw, p.Message)
		}
		params = append(params, p)
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	if err := enc.Encode(map[string]any{"source": os.Getenv("RPC_VECTORS_SOURCE"), "params": params}); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "rpc_v1_block_params.json"), buf.Bytes(), 0o644); err != nil {
		t.Fatal(err)
	}
	t.Logf("rpc_v1_block_params.json: %d parameters", len(params))
}
