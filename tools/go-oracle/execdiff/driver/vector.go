package main

import (
	"bytes"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"os"

	"github.com/zenon-network/go-zenon-v1/internal/crypto"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/types"
)

// Kinds of the records in a .chain file. A record is kind (1 byte), length (4 bytes, big endian), bytes.
const (
	recMomentum     byte = 1 // detailed momentum that go-zenon-v1 produced
	recRefusedBlock byte = 2 // user block that go-zenon-v1 refused in the state after the previous momentum
)

// vectorHeader is the .json file next to a .chain file.
type vectorHeader struct {
	Reference     string         `json:"reference"`
	Command       string         `json:"command"`
	Params        map[string]any `json:"params"`
	Momentums     int            `json:"momentums"`
	RefusedBlocks int            `json:"refused_blocks"`
	Accepted      int            `json:"receives_accepted"`
	Reverted      int            `json:"receives_reverted"`
	StateEntries  int            `json:"state_entries"`
	StateSHA3     string         `json:"state_sha3_256"`
	Genesis       string         `json:"genesis"`
}

// vectorWriter records a chain made by go-zenon-v1 for crates/zenon-node/tests/v1_execution_chains.rs.
// It writes nothing before finish, so a run that fails leaves the files of an earlier one as they are.
type vectorWriter struct {
	path    string
	command string
	chain   bytes.Buffer
	refused int
}

func (v *vectorWriter) record(kind byte, b []byte) {
	var h [5]byte
	h[0] = kind
	binary.BigEndian.PutUint32(h[1:], uint32(len(b)))
	v.chain.Write(append(h[:], b...))
}

// refusedBlock records b when the refusal does not depend on blocks that are only in the pool.
func (v *vectorWriter) refusedBlock(w *World, b *nom.AccountBlock) error {
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	committed, err := ms.GetAccountStore(b.Address).Identifier()
	if err != nil || committed != (types.HashHeight{Height: b.Height - 1, Hash: b.PreviousHash}) {
		return err
	}
	raw, err := b.EncodeRLP()
	if err != nil {
		return err
	}
	v.record(recRefusedBlock, raw)
	v.refused++
	return nil
}

// finish writes both files. The state digest covers the dump of the Go node.
func (v *vectorWriter) finish(w *World, reference string, genesisJSON []byte, stateDump string) error {
	dump, err := os.ReadFile(stateDump)
	if err != nil {
		return err
	}
	digest := crypto.SHA3256(dump)
	b, err := json.MarshalIndent(vectorHeader{
		Reference: reference, Command: v.command, Params: w.prof.rustParams(),
		Momentums: w.st.Momentums, RefusedBlocks: v.refused, Accepted: w.st.Accepted, Reverted: w.st.Reverted,
		StateEntries: w.st.StateKeys, StateSHA3: hex.EncodeToString(digest[:]), Genesis: string(genesisJSON),
	}, "", "  ")
	if err != nil {
		return err
	}
	files := map[string][]byte{v.path + ".chain": v.chain.Bytes(), v.path + ".json": append(b, '\n')}
	for path, content := range files {
		defer os.Remove(path + ".new") // it is still there only after an error
		if err := os.WriteFile(path+".new", content, 0o644); err != nil {
			return err
		}
	}
	for path := range files {
		if err := os.Rename(path+".new", path); err != nil {
			return err
		}
	}
	return nil
}
