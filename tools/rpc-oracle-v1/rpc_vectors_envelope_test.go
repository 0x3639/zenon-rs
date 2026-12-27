package rpc_test

import (
	"fmt"
	"slices"
	"strings"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
)

func init() {
	vecResults["envelope"] = vecEnvelope
	vecResults["batch"] = vecBatch
	vecResults["batch_response_budget"] = vecBatchBudget
}

// vecCalls are calls that every batch case can use: one with a result, one with an error of its
// handler, one that fails before a handler runs, and a notification of each.
var vecCalls = []string{
	`{"jsonrpc":"2.0","id":%d,"method":"embedded.pillar.getQsrRegistrationCost","params":[]}`,
	`{"jsonrpc":"2.0","id":%d,"method":"ledger.getMomentumByHash","params":["zz"]}`,
	`{"jsonrpc":"2.0","id":%d,"method":"no.such"}`,
	`{"jsonrpc":"2.0","method":"embedded.pillar.getQsrRegistrationCost","params":[%d]}`,
	`{"jsonrpc":"2.0","method":"no.such","params":[%d]}`,
}

// vecIDs holds one JSON text of every kind, the ones that are odd as an id included. An empty
// text stands for no id member at all.
var vecIDs = []string{
	``, `0`, `-0`, `1`, `-7`, `1.50`, `1e2`, `123456789012345678901234567890`, `""`, `"a"`,
	`"<&>\u2028\/\ud800"`, "\"\u2028\u00e9\"", "\"\xff\xe2\x80\"", `null`, `true`, `false`,
	`{}`, `{"a":1}`, `[]`, `[1]`,
}

func vecMember(name, value string) string {
	if value == "" {
		return ""
	}
	return fmt.Sprintf(`,%q:%s`, name, value)
}

// vecEnvelope covers payloads that hold one value: what counts as JSON, which members of a request
// matter, and which requests get no reply.
func vecEnvelope(t *testing.T) *vecScenario {
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	const call = `{"jsonrpc":"2.0","id":1,"method":"embedded.pillar.getQsrRegistrationCost","params":[]}`

	// Not JSON at all, cut off, or followed by something else. A blank payload never gets here:
	// HTTP answers it with nothing and WebSocket ends the connection.
	for _, s := range []string{
		"\ufeff", "\ufeff" + call,
		"\v" + call, "\u00a0" + call + "\u2029", call + " trailing", call + call, call + "\x00", call + "\xff",
		"x", "}", "]", ",", ":", "'", "\\", "\x00", "\x01", "\x07", "\x1f", "\x7f", "\x80", "\xa0", "\xad", "\xe9", "\xff", "é",
		"t", "tr", "tru", "true", "truex", "true x", "trx", "t\"", "t'", "fals", "false", "fale", "nul", "null", "nulL", "n\n", "nu\xff",
		"-", "-x", "-0", "-1", "0", "01", "0x10", "1", "1 2", "12", "1.", "1.x", "1.5", "1.5.5", "1e", "1ex", "1e+", "1e+x", "1E5", "1e5e",
		`"`, `"a`, `"a"`, `"a"b`, `"a\`, `"\x"`, `"\u"`, `"\u12`, `"\u12g4"`, `"\ud800"`, `"\"`, "\"a\nb\"", "\"\x00\"", "\"\xff\"",
		"{", "[", "{}", "[", "{]", "[}", `{"a"`, `{"a"}`, `{"a":`, `{"a":}`, `{"a":1`, `{"a":1,`, `{"a":1,}`, `{"a":1 "b":2}`,
		`{a:1}`, `{'a':1}`, `{1:2}`, `{"a":01}`, `{"a":tru}`, `{"a":"\x"}`, "{\"a\":\"\n\"}", `{"a":1}}`, `{"a":1}]`,
		"[1", "[1,", "[1,]", "[,]", "[1 2]", "[tru]", "[1]]", "/* c */" + call, "{} // c", call[:len(call)-1], call[:20],
		`{"a":"}"`, `{"a":"\"}`, `["]"`, `{"id":1,"method":"no.such"`, `{"id":1,,}`,
	} {
		e.raw([]byte(s))
	}

	// The nesting limit of 10,000 is checked before the syntax.
	for _, n := range []int{9999, 10000, 10001} {
		open, closed := strings.Repeat("[", n), strings.Repeat("]", n)
		e.raw([]byte(open + closed))
		e.raw([]byte(open))
		e.raw([]byte(open + "x"))
		e.raw([]byte(`{"id":1,"method":"no.such","params":` + open[1:] + closed[1:] + `}`))
		e.raw([]byte(`{"id":1,"method":"no.such","params":` + open + closed + `}`))
		e.raw([]byte("x" + open + closed))
		e.raw([]byte(`"` + open + `"`))
	}

	// Every kind of id with every way a request can end.
	for _, id := range vecIDs {
		for _, rest := range []string{
			`,"method":"embedded.pillar.getQsrRegistrationCost","params":[]`,
			`,"method":"embedded.pillar.getQsrRegistrationCost","params":[1]`,
			`,"method":"embedded.pillar.getQsrRegistrationCost","result":1`,
			`,"method":"no.such"`, `,"method":"no.<such>"`, ``, `,"method":null`, `,"method":""`, `,"method":5`, `,"method":[]`,
			`,"result":null`, `,"result":{"a":1}`, `,"error":null`, `,"error":{}`, `,"error":0`, `,"method":"","result":0`,
			`,"method":null,"error":"x"`, `,"method":true,"result":1`, `,"params":[1]`, `,"params":[1],"result":1`,
		} {
			e.raw([]byte(`{"jsonrpc":"2.0"` + vecMember("id", id) + rest + `}`))
		}
	}

	// Which member a name stands for, and which of two wins.
	for _, s := range []string{
		`{}`, `{"jsonrpc":"1.0","id":1,"method":"no.such"}`, `{"jsonrpc":7,"id":1,"method":"no.such"}`, `{"id":1,"method":"no.such"}`,
		`{"ID":1,"Method":"no.such"}`, `{"Id":1,"METHOD":"no.such","id":2}`, `{"id":2,"Id":1,"method":"a","METHOD":"b"}`,
		"{\"id\":1,\"method\":\"a.b\",\"re\u017fult\":1}", "{\"id\":1,\"re\u017fult\":1}", `{"\u0069d":1,"m\u0065thod":"no.such"}`,
		`{"id":1,"id":2,"method":"a.b","method":"c.d"}`, `{"id":1,"id":[],"method":"a.b"}`, `{"id":[],"id":1,"method":"a.b"}`,
		`{"id":1,"id":null,"method":"a.b"}`, `{"id":1,"method":"a.b","method":null}`, `{"id":1,"method":"a.b","method":5}`,
		`{"id":1,"method":5,"method":"a.b"}`, `{"id":1,"result":1,"result":null}`, `{"id":1,"error":1,"error":null}`,
		`{"id":1,"unknown":{"method":"a.b"},"method":"c.d"}`, `{"id":1,"method":"embedded.pillar.getQsrRegistrationCost","params":null}`,
		`{"id":1,"method":"embedded.pillar.getQsrRegistrationCost","params":{}}`,
		`{"id":1,"method":"embedded.pillar.getQsrRegistrationCost","params":"x"}`,
		`{"id":1,"method":"embedded.pillar.getQsrRegistrationCost","params":[1],"params":[]}`,
		`{"id":1,"method":"embedded.pillar.getQsrRegistrationCost","error":{},"result":{}}`,
		" {\n\t\"id\" : \r 1 , \"method\" : \"no.such\" } ", `{"id": "a b" ,"method":"no.such"}`,
	} {
		e.raw([]byte(s))
	}

	// Method names: the separator, the subscription suffixes, and how much of a name is repeated.
	for _, m := range []string{
		`.`, `no`, `no.`, `.such`, `ledger`, `ledger.`, `ledger.none`, `Ledger.getFrontierMomentum`, `ledger.GetFrontierMomentum`,
		` ledger.getFrontierMomentum`, `ledger.getFrontierMomentum `, `embedded.pillar`, `embedded.pillar.`, `foo.subscribe`,
		`foo.unsubscribe`, `foo.subscription`, `.subscribe`, `subscribe`, `unsubscribe`, `ledger.subscription`, `stats.subscribe`,
		`embedded.pillar.unsubscribe`, `ledger.subscribe`, `ledger.unsubscribe`, `rpc.modules`, `rpc.subscribe`, `\u0000`, `\ud800`,
		`<b>&\u2028`, strings.Repeat("m", 128), strings.Repeat("m", 129), strings.Repeat("é", 64), strings.Repeat("é", 65),
		strings.Repeat("m", 127) + "é", strings.Repeat("m", 126) + "\U0001f600",
	} {
		for _, rest := range []string{``, `,"params":[]`, `,"params":["momentums"]`} {
			e.raw([]byte(`{"jsonrpc":"2.0","id":1,"method":"` + m + `"` + rest + `}`))
		}
		e.raw([]byte(`{"jsonrpc":"2.0","method":"` + m + `"}`))
	}
	e.raw([]byte("{\"id\":1,\"method\":\"a.\xff\xe2\x80\"}"))
	e.raw([]byte("{\"id\":\"\xff\",\"method\":\"ledger.getMomentumByHash\",\"params\":[\"\xff\xe2\x80\"]}"))
	return e.out
}

// vecBatch covers arrays: the item limit, elements that are no requests, and which of the answers
// are left out.
func vecBatch(t *testing.T) *vecScenario {
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	batch := func(items ...string) { e.raw([]byte("[" + strings.Join(items, ",") + "]")) }
	call := func(kind, id int) string { return fmt.Sprintf(vecCalls[kind], id) }

	for _, s := range []string{
		`[]`, `[ ]`, `[] x`, `[[]]`, `[{}]`, `[{},{}]`, `[1]`, `[null]`, `["a",true,false,1.5]`, `[[` + call(0, 1) + `]]`,
		`[` + call(0, 1) + `,`, `[` + call(0, 1) + `,]`, `[` + call(0, 1) + `] trailing`, "\u00a0[ " + call(0, 1) + " , " + call(2, 2) + " ]",
	} {
		e.raw([]byte(s))
	}
	for kind := range vecCalls {
		batch(call(kind, 1))
		batch(call(kind, 1), call(kind, 2))
		batch(call(kind, 1), `7`, call(0, 3))
		batch(call(0, 1), call(kind, 2), `{}`, call(2, 3))
	}
	for _, id := range vecIDs {
		member := vecMember("id", id)
		batch(`{"jsonrpc":"2.0"`+member+`,"method":"no.such"}`, `{"jsonrpc":"2.0"`+member+`}`,
			`{"jsonrpc":"2.0"`+member+`,"result":null}`, `{"jsonrpc":"2.0"`+member+`,"method":7}`)
		batch(`{"jsonrpc":"2.0"` + member + `,"result":1}`)
	}
	batch(call(0, 1), call(0, 1), call(0, 1))
	batch(`{"id":1,"method":"foo.subscribe"}`, `{"id":2,"method":"ledger.subscribe","params":["momentums"]}`,
		`{"id":3,"method":"ledger.unsubscribe","params":["0x1"]}`)

	for _, n := range []int{1000, 1001} {
		for _, item := range []string{`1`, `{}`, `{"method":"no.such"}`, `{"id":1,"result":1}`, `{"id":1,"method":"no.such"}`, `[]`} {
			batch(slices.Repeat([]string{item}, n)...)
		}
	}
	// The whole array has to be JSON, also past the item limit.
	e.raw([]byte("[" + strings.Repeat("1,", 1000) + "1"))
	e.raw([]byte("[" + strings.Repeat("1,", 1000) + "x]"))
	return e.out
}

// vecBatchBudget repeats batches under response budgets around each of their answers' ends.
func vecBatchBudget(t *testing.T) *vecScenario {
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	call := func(kind, id int) string { return fmt.Sprintf(vecCalls[kind], id) }
	batches := [][]string{
		{call(0, 1)},
		{call(0, 1), call(1, 2), call(2, 3)},
		{call(3, 1), call(0, 2), call(3, 3), call(0, 4), call(4, 5)},
		{`7`, call(0, 1), `7`, `{}`, `{"id":[]}`, `{"id":5}`, `{"id":6,"result":1}`, `{"method":""}`, `{"id":null,"method":"a.b"}`},
		{call(0, 1), `{"id":"\u003c<","method":"embedded.pillar.getQsrRegistrationCost"}`, `[]`, "{\"id\":\"\xff\",\"method\":\"a.b\"}"},
		{`{}`, `{"id":{}}`, `{"id":5,"method":5}`, `{"id":true,"result":null}`, `{"id":false}`},
	}
	for _, items := range batches {
		payload := []byte("[" + strings.Join(items, ",") + "]")
		under := func(budget int) (*rpc.Dispatcher, string) {
			cfg := rpc.DefaultConfig()
			cfg.MaxBatchResponseBytes = budget
			d := rpc.NewServer(cfg, e.backend).Dispatcher()
			reply, _ := d.HandlePayload(t.Context(), payload)
			return d, string(reply)
		}
		// Each budget at which the reply is about to change or has just changed: every answer is
		// once exactly within it and once one byte over it.
		_, before := under(1)
		for budget := 1; ; budget++ {
			d, reply := under(budget)
			_, after := under(budget + 1)
			if budget == 1 || reply != before || reply != after {
				e.rawTo(d, payload)
				e.out.Cases[len(e.out.Cases)-1].BatchResponseBudget = budget
			}
			if before = reply; budget > len(reply) && !strings.Contains(reply, "-32003") {
				break
			}
		}
	}
	return e.out
}
