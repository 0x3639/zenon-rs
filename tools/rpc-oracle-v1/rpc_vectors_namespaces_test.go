package rpc_test

import (
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
)

func init() { vecResults["namespaces"] = vecNamespaces }

// vecNamespaces asks servers whose Endpoints enable other namespaces what they serve.
func vecNamespaces(t *testing.T) *vecScenario {
	e := newVecEnv(t, nil, storage.NewPatch())
	for _, endpoints := range [][]string{
		nil,
		{"ledger"},
		{"rpc"},
		{"embedded.token", "stats", "stats"},
		{" stats", "\tembedded.plasma\r\n", "\u00a0ledger\u2003", "\u200bembedded.htlc"},
		{""},
		{" ", "\t\n"},
		{"", "stats"},
		{"embedded"},
		{"embedded.*"},
		{"*"},
		{"Stats", "LEDGER"},
		{"ledgerSubscribe", "admin", "ledger,stats"},
	} {
		cfg := rpc.DefaultConfig()
		cfg.Endpoints = endpoints
		disp := rpc.NewServer(cfg, e.backend).Dispatcher()
		for _, req := range []string{
			`{"jsonrpc":"2.0","id":1,"method":"rpc.modules","params":[]}`,
			`[{"jsonrpc":"2.0","id":2,"method":"stats.syncInfo"},` +
				`{"jsonrpc":"2.0","id":3,"method":"ledger.getMomentumsByPage","params":[9,1]},` +
				`{"jsonrpc":"2.0","id":4,"method":"ledger.subscribe","params":["momentums"]},` +
				`{"jsonrpc":"2.0","id":5,"method":"embedded.token.getAll","params":[9,1]},` +
				`{"jsonrpc":"2.0","id":6,"method":"embedded.htlc.getById","params":[]}]`,
		} {
			e.rawTo(disp, []byte(req))
			e.out.Cases[len(e.out.Cases)-1].Endpoints = endpoints
		}
	}
	return e.out
}
