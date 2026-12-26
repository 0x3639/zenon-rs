package rpc_test

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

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
	out := vecEndedFile{Source: os.Getenv("RPC_VECTORS_SOURCE"), Scenarios: map[string][]vecCase{}}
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
