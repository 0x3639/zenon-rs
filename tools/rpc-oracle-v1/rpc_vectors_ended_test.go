package rpc_test

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/0x3639/go-zenon-v1/internal/types"
)

// vecEnded is the context of a call that ends right after the dispatcher has looked at it: that
// waits for Done, while handlers ask for Err.
type vecEnded struct{ context.Context }

func (vecEnded) Err() error { return context.Canceled }

type vecEndedFile struct {
	Source string `json:"source"`
	// By the scenario of rpc_v1_results.json whose chain is asked.
	Scenarios map[string][]vecCase `json:"scenarios"`
	// What a server answers to a call whose time is up before it starts.
	Expired []vecCase `json:"expired"`
	// What a publish answers that comes during a reorg, by what ends it.
	Reorg map[string]vecCase `json:"reorg"`
}

// vecExpired is answered by a server with all methods.
func vecExpired(t *testing.T) []vecCase {
	const frontier, height = `"ledger.getFrontierMomentum","params":[]`, `"ledger.getMomentumsByHeight","params":[]`
	call := func(id, rest string) string {
		return fmt.Sprintf(`{"jsonrpc":"2.0","id":%s,"method":%s}`, id, rest)
	}
	notification := `{"jsonrpc":"2.0","method":` + frontier + `}`
	reply := `{"jsonrpc":"2.0","id":9,"result":true}`
	unknown := call(`"u"`, `"ledger.unknown"`)
	batch := func(elements ...string) string { return "[" + strings.Join(elements, ",") + "]" }
	payloads := []string{
		call("1", frontier), call("2", height), call("null", frontier), call("{}", frontier),
		call("3", `"ledger.string","params":[1]`), call("4", `"ledger.subscribe","params":["momentums"]`),
		call("5", `"rpc.modules"`), call("6", `"ledger.publishRawTransaction","params":[{}]`),
		unknown, notification, reply, `{"id":7}`, `{`, `1`,
		batch(), batch("1"), batch(notification), batch(notification, notification, reply),
		batch(call("1", frontier), notification, unknown, "[]", call("[]", frontier), reply, `{"id":7}`, call(`"é"`, height)),
		batch(notification, call("77", height)),
	}
	e := newVecEnv(t, nil, nil)
	defer e.close()
	d := e.dispatcher()
	ctx, cancel := context.WithTimeout(context.Background(), 0)
	defer cancel()
	cases := make([]vecCase, len(payloads))
	for i, payload := range payloads {
		cases[i] = vecAnswer(ctx, d, []byte(payload))
	}
	return cases
}

// vecReorg publishes while a reorg is running. The block does not matter: nothing looks at it
// before the reorg is over.
func vecReorg(t *testing.T) map[string]vecCase {
	const publish = `{"jsonrpc":"2.0","id":1,"method":"ledger.publishRawTransaction","params":[{}]}`
	e := newVecEnv(t, nil, nil)
	defer e.close()
	e.mp.AcquireInsert()
	defer e.mp.ReleaseInsert()
	defer e.ap.EndReorgWindow(e.ap.BeginReorgWindow())

	cases := map[string]vecCase{}
	for end, timeout := range map[string]time.Duration{
		"time up before": 0, "time up during": time.Second, "client gone during": time.Hour,
	} {
		ctx, cancel := context.WithTimeout(context.Background(), timeout)
		waited := make(chan bool)
		go func() {
			for e.ap.AdmissionsWaitingOnReorg() == 0 {
				if errors.Is(ctx.Err(), context.DeadlineExceeded) {
					waited <- false
					return
				}
				time.Sleep(time.Millisecond)
			}
			if end == "client gone during" {
				cancel()
			}
			waited <- true
		}()
		cases[end] = vecAnswer(ctx, e.dispatcher(), []byte(publish))
		if waits := end != "time up before"; <-waited != waits {
			t.Fatalf("%s: a wait for the reorg: %v", end, !waits)
		}
		cancel()
	}
	return cases
}

// askEnded records what a call that has ended is answered, if it only reads.
func (e *vecEnv) askEnded(request string) {
	e.t.Helper()
	if method := vecMethod(request); method != "" && method != "ledger.publishRawTransaction" {
		e.out.ended = append(e.out.ended, vecAnswer(vecEnded{context.Background()}, e.dispatcher(), []byte(request)))
	}
}

// vecMethod is the method of a single request, empty for any other payload.
func vecMethod(request string) string {
	var r struct {
		Method string `json:"method"`
	}
	if json.Unmarshal([]byte(request), &r) != nil {
		return ""
	}
	return r.Method
}

// TestWriteRPCEndedVectors writes what the methods that look at their context answer to a call
// that has ended, for every request of a scenario that names one of them and for the parameters
// that they refuse. Some requests get their answer before the method looks.
func TestWriteRPCEndedVectors(t *testing.T) {
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	out := vecEndedFile{
		Source: os.Getenv("RPC_VECTORS_SOURCE"), Scenarios: map[string][]vecCase{}, Expired: vecExpired(t),
		Reorg: vecReorg(t),
	}
	for name, build := range map[string]func(*testing.T) *vecScenario{"embedded": vecEmbedded, "ledger": vecLedger} {
		answers := build(t).ended
		looks := map[string]bool{}
		for _, c := range answers {
			if strings.Contains(c.Response, context.Canceled.Error()) {
				looks[vecMethod(c.Request)] = true
			}
		}
		for _, c := range answers {
			if looks[vecMethod(c.Request)] {
				out.Scenarios[name] = append(out.Scenarios[name], c)
			}
		}
		t.Logf("%s: %d methods, %d cases", name, len(looks), len(out.Scenarios[name]))
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	vecOK(t, enc.Encode(out))
	vecOK(t, os.WriteFile(filepath.Join(dir, "rpc_v1_ended.json"), buf.Bytes(), 0o644))
}

// askEndedPages asks for a page that is too large, for one that is not and for an empty one.
func (e *vecEnv) askEndedPages() {
	e.t.Helper()
	addr := types.PillarContract.String()
	for _, page := range []string{"0,1025", "0,1024", "0,0"} {
		ask := func(method, params string) {
			e.askEnded(fmt.Sprintf(`{"jsonrpc":"2.0","id":1,"method":"embedded.%s","params":[%s%s]}`, method, params, page))
		}
		for _, contract := range []string{"pillar", "sentinel", "stake", "liquidity"} {
			ask(contract+".getFrontierRewardByPage", fmt.Sprintf(`%q,`, addr))
		}
		for _, name := range []string{"Alpha", strings.Repeat("x", 41)} {
			ask("pillar.getPillarEpochHistory", fmt.Sprintf(`%q,`, name))
		}
		ask("pillar.getPillarsHistoryByEpoch", `7,`)
		ask("plasma.getEntriesByAddress", fmt.Sprintf(`%q,`, addr))
		for _, list := range []string{"Networks", "WrapTokenRequests", "UnsignedWrapTokenRequests", "UnwrapTokenRequests"} {
			ask("bridge.getAll"+list, "")
		}
		ask("bridge.getAllWrapTokenRequestsByToAddress", `"0x00",`)
		ask("bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId", `"0x00",1,1,`)
		ask("bridge.getAllUnwrapTokenRequestsByToAddress", `"none",`)
	}
}
