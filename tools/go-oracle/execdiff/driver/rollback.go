package main

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/zenon-network/go-zenon-v1/internal/node"
)

// parseDepths reads "1,100": how many momentums each rollback goes back.
func parseDepths(s string) ([]uint64, error) {
	var out []uint64
	for _, x := range strings.Split(s, ",") {
		depth, err := strconv.ParseUint(x, 10, 64)
		if err != nil || depth == 0 {
			return nil, fmt.Errorf("%q is no number from 1 on", x)
		}
		out = append(out, depth)
	}
	return out, nil
}

// goData is the data directory of the Go node of a run with -rollbacks.
func goData(dir string) string { return filepath.Join(dir, "go-data") }

// Rollback stops the node, takes the chain in its data directory back as znnd rollback does, and starts
// it again. It returns what was done, but not whether consensus points were deleted: go-zenon-v1 stores
// those of a period when somebody asks for them, and zenon-rs when the period is over.
func (n *GoNode) Rollback(height uint64) (string, error) {
	if err := n.Close(); err != nil {
		return "", &nodeFailure{"go", err}
	}
	done, err := node.Rollback(context.Background(), &node.Config{DataPath: n.data}, node.RollbackOptions{TargetHeight: height, Params: n.params})
	if err != nil {
		return "", err
	}
	again, err := n.reopen()
	if err != nil {
		return "", err
	}
	*n = *again
	return fmt.Sprintf("from %d %s to %d %s in %d chunks, cache %s %d -> %d",
		done.FromHeight, done.FromHash, done.CurrentHeight, done.CurrentHash, done.ChunksCompleted,
		done.CacheAction, done.CacheFromHeight, done.CacheToHeight), nil
}

func (r *RustNode) Rollback(height uint64) (string, error) {
	resp, err := r.do(map[string]any{"op": "rollback", "height": height})
	if err != nil {
		return "", err
	}
	return resp.Rollback, nil
}

// rollBack takes both nodes back by each of the depths, and each time lets them import the momentums
// again. Both must say that they did the same, and have the same state before and after.
func (w *World) rollBack(depths []uint64) error {
	if len(depths) == 0 {
		return nil
	}
	must(w.arch.Flush())
	chain, err := readChain(filepath.Join(w.dir, "chain.txt"))
	if err != nil {
		return err
	}
	for _, depth := range depths {
		top := w.height
		if depth >= top {
			return fmt.Errorf("a chain of %d momentums can not go back by %d", top, depth)
		}
		height := top - depth
		at := fmt.Sprintf("rollback from %d to %d", top, height)
		did, goErr := w.g.Rollback(height)
		rustDid, rustErr := w.rust().(*RustNode).Rollback(height)
		if failure := failureOf(goErr, rustErr); failure != nil {
			return fmt.Errorf("%w, at the %s", failure, at)
		}
		if goErr != nil && rustErr != nil {
			return fmt.Errorf("both nodes refuse the %s: go says %v, rust says %v", at, goErr, rustErr)
		}
		if cmp.Or(goErr, rustErr) != nil || did != rustDid {
			return &Divergence{fmt.Sprintf("%s: go says %q %v, rust says %q %v", at, did, goErr, rustDid, rustErr)}
		}
		if w.last, err = w.g.mp.Frontier(); err != nil {
			return &nodeFailure{"go", err}
		}
		if w.height = w.last.Height; w.height != height {
			return &nodeFailure{"go", errors.New("another frontier after the " + at)}
		}
		if err := w.dumpCompare(); err != nil {
			return fmt.Errorf("%w, after the %s", err, at)
		}
		// chain begins with momentum 2.
		if _, err := w.replayChain(chain[height-1:], height+1); err != nil {
			return fmt.Errorf("%w, after the %s", err, at)
		}
		w.st.Rollbacks++
	}
	return nil
}
