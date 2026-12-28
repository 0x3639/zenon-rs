package main

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/node"
)

// canceledLater is a context that is canceled once somebody has asked for its error so many times.
type canceledLater struct {
	context.Context
	left int
}

func (c *canceledLater) Err() error {
	if c.left == 0 {
		return context.Canceled
	}
	c.left--
	return nil
}

// TestWriteRollback records what `znnd rollback` prints when it is canceled, wherever it asks for
// that, and how it describes each thing that can happen to the chain cache.
func TestWriteRollback(t *testing.T) {
	type record struct {
		Result *node.RollbackResult `json:"result"`
		Error  string               `json:"error"`
		Code   int                  `json:"code"`
		Stderr string               `json:"stderr"`
	}
	records := []record{}
	rollback := func(asked int, with func(ctx context.Context, req *rollbackCLIRequest)) {
		dir := filepath.Join(t.TempDir(), "d")
		if err := os.CopyFS(dir, os.DirFS(os.Getenv("CHAIN"))); err != nil {
			t.Fatal(err)
		}
		cfg := node.DefaultConfig()
		cfg.DataPath = dir
		opts := node.RollbackOptions{TargetHeight: 40, ChunkSize: 30, Compact: true}
		with(&canceledLater{context.Background(), asked}, &rollbackCLIRequest{cfg, opts})
	}
	for asked, done := 0, false; !done; asked++ {
		var r record
		rollback(asked, func(ctx context.Context, req *rollbackCLIRequest) {
			res, err := node.Rollback(ctx, req.cfg, req.opts)
			if err == nil {
				done = true
				return
			}
			if res != nil {
				res.DataPath = ""
			}
			r.Result, r.Error = res, err.Error()
		})
		if done {
			break
		}
		rollback(asked, func(ctx context.Context, req *rollbackCLIRequest) {
			var stdout, stderr bytes.Buffer
			r.Code = runRollback(ctx, req, &stdout, &stderr)
			if stdout.Len() != 0 {
				t.Fatal(stdout.String())
			}
			r.Stderr = stderr.String()
		})
		if n := len(records); n == 0 || records[n-1].Stderr != r.Stderr {
			records = append(records, r)
		}
	}

	caches := map[string]string{}
	for _, action := range []node.RollbackCacheAction{
		node.CacheActionUnchanged, node.CacheActionAlreadyAligned, node.CacheActionKeptPrefix,
		node.CacheActionPopped, node.CacheActionReset, node.CacheActionRebuilt,
	} {
		caches[string(action)] = formatRollbackCacheSummary(&node.RollbackResult{
			CacheAction: action, CacheFromHeight: 12, CacheToHeight: 34,
		})
	}

	var out bytes.Buffer
	encoder := json.NewEncoder(&out)
	encoder.SetEscapeHTML(false)
	encoder.SetIndent("", " ")
	if err := encoder.Encode(map[string]any{
		"commit":   os.Getenv("GO_ZENON_V1_COMMIT"),
		"canceled": records,
		"caches":   caches,
	}); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(os.Getenv("ROLLBACK_OUT"), out.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
}
