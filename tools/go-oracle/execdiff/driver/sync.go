package main

import (
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"

	"github.com/zenon-network/go-zenon-v1/internal/chain"
	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/p2p"
	"github.com/zenon-network/go-zenon-v1/internal/protocol"
	"github.com/zenon-network/go-zenon-v1/internal/types"
)

// Batches of momentums, given to the function that a sync session of each node calls with what it has
// downloaded: Preverify and ReorgManager.ApplyAttributedBatchPreverified of go-zenon-v1, which
// manager.go passes to its downloader, and insert_preverified_chain of zenon-rs (sync.rs).

// A batchVerdict is what a node says about a batch.
type batchVerdict struct {
	Kind string `json:"kind"`
	// The momentum that a rejection or a deferral names.
	Height uint64 `json:"height"`
	Hash   string `json:"hash"`
	// Whom a rejection is held against: 0 is the peer whose list the batch follows, n the one who
	// delivered its n-th momentum, and -1 nobody.
	Peer int    `json:"peer"`
	Text string `json:"text"` // the reason
}

const (
	batchTaken        = "taken"
	batchKnown        = "already canonical"
	batchMisplaced    = "misplaced"
	batchInconclusive = "not longer"
	batchRejected     = "rejected"
	batchDeferred     = "deferred"
	batchUnknownSpork = "unknown spork"
	batchRefused      = "refused" // for a reason that is held against nobody
	batchDropped      = "dropped" // only zenon-rs: the sync leaves a peer that it does not quarantine
)

// compared is what of a verdict has to be the same. A node that rejects or defers, or whose batch says
// nothing new, does the same whatever the reason is, and go-zenon-v1 gives none while a deferral lasts. Of a batch
// that is refused and held against nobody, the reason is all there is.
func (v batchVerdict) compared() batchVerdict {
	if v.Kind == batchRefused {
		v.Text = reason(v.Text)
	} else {
		v.Text = ""
	}
	return v
}

// reason is the text of a refusal without its variable parts and in the words of go-zenon-v1.
func reason(text string) string {
	return sameReason.Replace(invariant(text))
}

var sameReason = strings.NewReplacer(
	" - external=# generated=#", "", " expected # but got #", "", "expected # but got #: ", "",
	"momentums to insert do not chain: {# #} does not extend {# #}", "protocol: candidate momentum batch is not contiguous: index # (h=# prev=#) does not extend index # (h=# hash=#)",
	"side-chain momentum was already rejected", "protocol: candidate momentum batch contains previously rejected momentum",
	"protocol: momentum is ahead of the local clock: momentum timestamp is in the future (more than # seconds)", "momentum is ahead of the local clock",
)

func (v batchVerdict) String() string {
	switch v.Kind {
	case batchRejected, batchDropped:
		return fmt.Sprintf("%s because of momentum %d %s from peer %d (%s)", v.Kind, v.Height, v.Hash, v.Peer, v.Text)
	case batchDeferred:
		return fmt.Sprintf("%s because of momentum %d %s (%s)", v.Kind, v.Height, v.Hash, v.Text)
	default:
		return fmt.Sprintf("%s (%s)", v.Kind, v.Text)
	}
}

// A syncNode can also take batches.
type syncNode interface {
	Backend
	// ImportBatch gives the node momentums as a sync session does, and returns its verdict and its
	// frontier after it. An error is no verdict.
	ImportBatch(batch [][]byte, now uint64) (batchVerdict, types.HashHeight, error)
}

// peerOf makes the identity of a peer from its number in a batchVerdict.
func peerOf(n int) p2p.NodeID { return p2p.NodeID{1, byte(n >> 8), byte(n)} }

func peerNumber(id p2p.NodeID) int { return int(id[1])<<8 | int(id[2]) }

// newReorgManager makes it as newProtocolManager in internal/protocol does. What it remembers for some
// time counts in real time, as in the Rust node, and not in that of the chain.
func (n *GoNode) newReorgManager() (*protocol.ReorgManager, error) {
	real := common.RealClock{}
	return protocol.NewReorgManager(protocol.ReorgConfig{
		MomentumPool: n.mp, NomStore: n.nom, AccountPool: n.ap, MomentumVM: n.mvm, SealVerifier: n.cons,
		Pipeline: n.pipe, Params: n.params, Clock: n.clock,
		Quarantine: protocol.NewPeerQuarantine(protocol.PeerQuarantineTTL, protocol.PeerQuarantineCap, real),
		Rejected:   protocol.NewRejectedCandidates(protocol.RejectedCandidatesTTL, protocol.RejectedCandidatesCap, real),
		EmbeddedReceiveCache: protocol.NewEmbeddedReceiveCache(
			protocol.EmbeddedReceiveCacheCap, protocol.EmbeddedReceiveCacheMaxBytes, protocol.ImportDeferredCooldown, real),
	})
}

func (n *GoNode) ImportBatch(raw [][]byte, now uint64) (batchVerdict, types.HashHeight, error) {
	var none batchVerdict
	broken := func(err error) (batchVerdict, types.HashHeight, error) {
		return none, types.HashHeight{}, &nodeFailure{"go", err}
	}
	if n.reorg == nil {
		var err error
		if n.reorg, err = n.newReorgManager(); err != nil {
			return broken(err)
		}
	}
	from := protocol.BatchAttribution{Session: peerOf(0)}
	var batch []*nom.DetailedMomentum
	for i, one := range raw {
		dm, err := nom.DecodeDetailedMomentumRLP(one)
		if err != nil {
			return broken(fmt.Errorf("decode: %w", err)) // no peer delivers such a momentum
		}
		batch = append(batch, dm)
		from.Deliverers = append(from.Deliverers, peerOf(i+1))
	}
	n.clock.SetUnix(int64(now))
	ctx := context.Background()
	pre, err := n.pipe.Preverify(ctx, batch)
	if err != nil {
		return broken(err)
	}
	_, err = n.reorg.ApplyAttributedBatchPreverified(ctx, from, pre)
	v := batchVerdict{Kind: batchTaken}
	if err != nil {
		v.Text = err.Error()
	}
	var deferred *protocol.ImportDeferredError
	switch rejected, ok := protocol.IsSideChainRejected(err); {
	case err == nil:
	case ok:
		v.Kind, v.Height, v.Hash, v.Peer = batchRejected, rejected.Height, hex.EncodeToString(rejected.MomentumHash[:]), peerNumber(rejected.OriginPeer)
		if rejected.OriginPeer.IsZero() { // then the downloader blames nobody
			v.Peer = -1
		}
		if v.Text = ""; rejected.Cause != nil {
			v.Text = rejected.Cause.Error()
		}
	case errors.Is(err, chain.ErrCanonicalStateUncertain):
		return broken(err)
	case errors.Is(err, chain.ErrUnknownActiveSpork):
		v.Kind = batchUnknownSpork
	case errors.Is(err, protocol.ErrBatchAlreadyCanonical):
		v.Kind = batchKnown
	case errors.Is(err, protocol.ErrBatchMisplaced):
		v.Kind = batchMisplaced
	case errors.Is(err, protocol.ErrBatchInconclusive):
		v.Kind = batchInconclusive
	case errors.As(err, &deferred):
		v.Kind, v.Hash, v.Text = batchDeferred, hex.EncodeToString(deferred.MomentumHash[:]), ""
		for _, dm := range batch {
			if dm.Momentum.Hash == deferred.MomentumHash {
				v.Height = dm.Momentum.Height
			}
		}
		if deferred.Cause != nil {
			v.Text = deferred.Cause.Error()
		}
	default:
		v.Kind = batchRefused
	}
	head, err := n.mp.Frontier()
	if err != nil {
		return broken(err)
	}
	return v, head.Identifier(), nil
}

func (r *RustNode) ImportBatch(raw [][]byte, now uint64) (batchVerdict, types.HashHeight, error) {
	batch := make([]string, len(raw))
	for i, one := range raw {
		batch[i] = hex.EncodeToString(one)
	}
	resp, err := r.do(map[string]any{"op": "import_batch", "batch": batch, "t": now})
	if err != nil {
		return batchVerdict{}, types.HashHeight{}, err
	}
	if resp.Batch == nil || resp.Frontier == nil {
		return batchVerdict{}, types.HashHeight{}, r.fail(errors.New("no verdict on a batch or no frontier after it"))
	}
	hash, err := hex.DecodeString(resp.Frontier.Hash)
	if err != nil || len(hash) != len(types.Hash{}) {
		return batchVerdict{}, types.HashHeight{}, r.fail(fmt.Errorf("frontier %q", resp.Frontier.Hash))
	}
	return *resp.Batch, types.HashHeight{Height: resp.Frontier.Height, Hash: types.Hash(hash)}, nil
}
