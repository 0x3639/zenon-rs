package main

import (
	"encoding/json"
	"fmt"
	"strings"

	"github.com/0x3639/go-zenon-v1/internal/nom"
)

// JSONDecodeCase is one JSON text and what go-zenon-v1 reads from it. Decoded is the value
// written back as JSON.
type JSONDecodeCase struct {
	Name      string  `json:"name"`
	Type      string  `json:"type"` // account_block, momentum or detailed_momentum
	InputJSON string  `json:"input_json"`
	Valid     bool    `json:"valid"`
	Decoded   string  `json:"decoded_json,omitempty"`
	Error     *string `json:"error,omitempty"`
}

// jsonDecodeCases covers keys that occur more than once, null values, values of another JSON type
// and keys in another letter case.
func jsonDecodeCases() []JSONDecodeCase {
	const nonce = `"nonce":"0000000000000001"`
	var (
		h1  = strings.Repeat("11", 32)
		h2  = strings.Repeat("22", 32)
		a1  = User1.Address.String()
		a2  = User2.Address.String()
		zts = "zts1znnxxxxxxxxxxxxx9z4ulx"
		qsr = "zts1qsrxxxxxxxxxxxxxmrhjll"
	)
	// obj joins members to an object; block adds the nonce every block needs.
	obj := func(members ...string) string { return "{" + strings.Join(members, ",") + "}" }
	block := func(members ...string) string { return obj(append(members, nonce)...) }
	twice := func(key, first, second string) string {
		return fmt.Sprintf(`"%s":%s,"%s":%s`, key, first, key, second)
	}
	str := func(s string) string { return `"` + s + `"` }

	blockFields := []struct{ key, value string }{
		{"version", "3"}, {"chainIdentifier", "4"}, {"blockType", "5"}, {"hash", str(h1)},
		{"previousHash", str(h1)}, {"height", "6"}, {"momentumAcknowledged", `{"hash":"` + h1 + `","height":7}`},
		{"address", str(a1)}, {"toAddress", str(a1)}, {"amount", str("100")}, {"tokenStandard", str(zts)},
		{"fromBlockHash", str(h1)}, {"descendantBlocks", "[" + block(`"height":8`) + "]"},
		{"data", str("AQID")}, {"fusedPlasma", "9"}, {"difficulty", "10"}, {"basePlasma", "11"},
		{"usedPlasma", "12"}, {"changesHash", str(h1)}, {"publicKey", str("BAUG")}, {"signature", str("BwgJ")},
	}
	momentumFields := []struct{ key, value string }{
		{"version", "3"}, {"chainIdentifier", "4"}, {"hash", str(h1)}, {"previousHash", str(h1)},
		{"height", "5"}, {"timestamp", "6"}, {"data", str("AQID")},
		{"content", `[{"address":"` + a1 + `","hash":"` + h1 + `","height":7}]`}, {"changesHash", str(h1)},
		{"publicKey", str("BAUG")}, {"signature", str("BwgJ")}, {"nextFusionPrice", "8"}, {"nextWorkPrice", "9"},
	}

	var cases []JSONDecodeCase
	add := func(typ, name, input string) {
		var value interface{}
		switch typ {
		case "account_block":
			value = new(nom.AccountBlock)
		case "momentum":
			value = new(nom.Momentum)
		case "detailed_momentum":
			value = new(nom.DetailedMomentum)
		default:
			panic("unknown type " + typ)
		}
		err := json.Unmarshal([]byte(input), value)
		c := JSONDecodeCase{Name: name, Type: typ, InputJSON: input, Valid: err == nil, Error: errStr(err)}
		if err == nil {
			out, err := json.Marshal(value)
			if err != nil {
				panic(err)
			}
			c.Decoded = string(out)
		}
		cases = append(cases, c)
	}

	// Every field, followed by the same key with null.
	for _, f := range blockFields {
		add("account_block", f.key+"_then_null", block(twice(f.key, f.value, "null")))
	}
	for _, f := range momentumFields {
		add("momentum", f.key+"_then_null", obj(twice(f.key, f.value, "null")))
	}

	ab := func(name string, members ...string) { add("account_block", name, block(members...)) }
	ab("amount_null_then_value", twice("amount", "null", `"100"`))
	ab("amount_twice", twice("amount", `"100"`, `"200"`))
	ab("amount_negative_then_valid", twice("amount", `"-1"`, `"100"`))
	ab("amount_negative_then_null", twice("amount", `"-1"`, "null"))
	ab("amount_empty_then_valid", twice("amount", `""`, `"100"`))
	ab("amount_text_then_valid", twice("amount", `"abc"`, `"100"`))
	ab("amount_too_long_then_valid", twice("amount", str(strings.Repeat("9", 78)), `"100"`))
	ab("amount_valid_then_negative", twice("amount", `"100"`, `"-1"`))
	ab("amount_number", `"amount":100`)
	ab("amount_other_case_negative_then_valid", `"AMOUNT":"-1","amount":"100"`)

	add("account_block", "nonce_then_null", obj(twice("nonce", `"0000000000000001"`, "null")))
	add("account_block", "nonce_null_then_value", obj(twice("nonce", "null", `"0000000000000001"`)))
	add("account_block", "nonce_twice", obj(twice("nonce", `"0000000000000001"`, `"0000000000000002"`)))
	add("account_block", "nonce_invalid_then_valid", obj(twice("nonce", `"zz"`, `"0000000000000001"`)))
	add("account_block", "nonce_empty_then_valid", obj(twice("nonce", `""`, `"0000000000000001"`)))
	add("account_block", "nonce_missing", `{"height":1}`)
	add("account_block", "null", "null")

	for _, key := range []string{"hash", "previousHash", "fromBlockHash", "changesHash"} {
		ab(key+"_twice", twice(key, str(h1), str(h2)))
		ab(key+"_invalid_then_valid", twice(key, `"11"`, str(h1)))
	}
	for _, key := range []string{"address", "toAddress"} {
		ab(key+"_twice", twice(key, str(a1), str(a2)))
		ab(key+"_invalid_then_valid", twice(key, `"z1"`, str(a1)))
	}
	ab("tokenStandard_twice", twice("tokenStandard", str(zts), str(qsr)))
	ab("tokenStandard_invalid_then_valid", twice("tokenStandard", `"zts1"`, str(zts)))
	ab("height_twice", twice("height", "1", "2"))
	ab("height_text_then_number", twice("height", `"1"`, "2"))

	ab("momentumAcknowledged_height_then_hash", twice("momentumAcknowledged", `{"height":5}`, `{"hash":"`+h1+`"}`))
	ab("momentumAcknowledged_then_empty", twice("momentumAcknowledged", `{"hash":"`+h1+`","height":5}`, "{}"))
	ab("momentumAcknowledged_inner_null", `"momentumAcknowledged":{"height":5,"height":null,"hash":"`+h1+`","hash":null}`)
	ab("momentumAcknowledged_invalid_then_valid", twice("momentumAcknowledged", `{"hash":"11"}`, `{"height":5}`))

	for _, key := range []string{"data", "publicKey", "signature"} {
		ab(key+"_twice", twice(key, `"AQID"`, `"BA=="`))
		ab(key+"_then_empty", twice(key, `"AQID"`, `""`))
		ab(key+"_invalid_then_valid", twice(key, `"!"`, `"AQID"`))
		ab(key+"_array", `"`+key+`":[1,2,3]`)
		ab(key+"_array_then_valid", twice(key, "[1,2,3]", `"AQID"`))
	}

	desc := func(name, first, second string) { ab(name, twice("descendantBlocks", first, second)) }
	desc("descendantBlocks_then_empty", "["+block(`"height":7`)+"]", "[]")
	desc("descendantBlocks_without_nonce_second", "["+block(`"height":7`)+"]", `[{"height":8}]`)
	desc("descendantBlocks_without_height_second", "["+block(`"height":7`)+"]", "["+block()+"]")
	desc("descendantBlocks_longer_second", "["+block(`"height":7`)+"]", "["+block(`"height":8`)+","+block()+"]")
	desc("descendantBlocks_shorter_second", "["+block(`"height":7`)+","+block(`"height":9`)+"]", "["+block(`"height":8`)+"]")
	desc("descendantBlocks_null_entry_then_valid", "[null]", "["+block(`"height":8`)+"]")
	desc("descendantBlocks_without_nonce_then_valid", `[{"height":7}]`, "["+block(`"height":8`)+"]")
	desc("descendantBlocks_negative_amount_then_valid", "["+block(`"amount":"-1"`)+"]", "[]")
	ab("descendantBlocks_null_entry_at_1", `"descendantBlocks":[`+block()+",null]")
	ab("descendantBlocks_nested_null_entry", `"descendantBlocks":[`+block()+","+block(`"descendantBlocks":[null]`)+"]")
	ab("descendantBlocks_nested_amount_too_long", `"descendantBlocks":[`+block()+","+block(`"amount":"`+strings.Repeat("9", 78)+`"`)+"]")
	ab("descendantBlocks_nonce_then_null", `"descendantBlocks":[`+obj(twice("nonce", `"0000000000000001"`, "null"))+"]")
	ab("descendantBlocks_amount_then_null", `"descendantBlocks":[`+block(twice("amount", `"100"`, "null"))+"]")
	ab("descendantBlocks_without_nonce_before_negative_amount", `"descendantBlocks":[{"height":2}],"amount":"-1"`)

	ab("keys_in_another_case", `"VERSION":2,"Height":3,"momentumacknowledged":{"HEIGHT":4}`)
	ab("keys_with_unicode_folding", `"ver\u017fion":2,"bloc\u212aType":3,"momentumAcknowledged":{"ha\u017fh":"`+h1+`","height":4}`)

	mom := func(name string, members ...string) { add("momentum", name, obj(members...)) }
	header := func(members ...string) string { return "[" + obj(members...) + "]" }
	mom("content_twice", twice("content", header(`"address":"`+a1+`"`, `"height":7`), header(`"hash":"`+h1+`"`)))
	mom("content_longer_second", twice("content", header(`"height":7`), `[{},{"height":8}]`))
	mom("content_then_empty", twice("content", header(`"height":7`), "[]"))
	mom("content_null_entry", `"content":[{"height":7},null]`)
	mom("content_inner_null", `"content":[{"height":7,"height":null,"hash":"`+h1+`","hash":null}]`)
	mom("content_invalid_then_valid", twice("content", header(`"hash":"11"`), header(`"height":7`)))
	mom("content_keys_with_unicode_folding", `"content":[{"addre\u017f\u017f":"`+a1+`","ha\u017fh":"`+h1+`"}]`)
	for _, key := range []string{"hash", "previousHash", "changesHash"} {
		mom(key+"_twice", twice(key, str(h1), str(h2)))
		mom(key+"_invalid_then_valid", twice(key, `"11"`, str(h1)))
	}
	mom("timestamp_text_then_number", twice("timestamp", `"1"`, "2"))
	for _, key := range []string{"data", "publicKey", "signature"} {
		mom(key+"_twice", twice(key, `"AQID"`, `"BA=="`))
		mom(key+"_invalid_then_valid", twice(key, `"!"`, `"AQID"`))
		mom(key+"_array", `"`+key+`":[1,2,3]`)
	}
	mom("keys_in_another_case", `"VERSION":2,"nextworkprice":3`)
	mom("keys_with_unicode_folding", `"ver\u017fion":2,"nextWor\u212aPrice":3`)
	add("momentum", "null", "null")

	dm := func(name string, members ...string) { add("detailed_momentum", name, obj(members...)) }
	dm("momentum_twice", twice("momentum", `{"height":5,"data":"AQID"}`, `{"version":2}`))
	dm("momentum_then_null", twice("momentum", `{"height":5}`, "null"))
	dm("momentum_null_then_value", twice("momentum", "null", `{"height":5}`))
	dm("momentum_invalid_then_valid", twice("momentum", `{"hash":"11"}`, `{"height":5}`))
	dm("blocks_twice", twice("blocks", "["+block(`"height":7`, `"amount":"5"`)+"]", "["+block()+","+block(`"height":8`)+"]"))
	dm("blocks_then_null", twice("blocks", "["+block()+"]", "null"))
	dm("blocks_invalid_then_valid", twice("blocks", "["+block(`"amount":"-1"`)+"]", "["+block()+"]"))
	dm("keys_with_unicode_folding", `"bloc\u212a\u017f":[`+block()+"]", `"momentum":{"height":5}`)
	add("detailed_momentum", "null", "null")
	return cases
}
