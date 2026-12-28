package main

import (
	"bytes"
	"fmt"
	"strings"

	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
)

type PatchDBVectors struct {
	Meta                VectorMeta            `json:"meta"`
	Patches             []PatchDumpVector     `json:"patches"`
	PrefixPatchValues   []PrefixPatchVector   `json:"prefix_patch_values"`
	RemoveKeys          []RemoveKeysVector    `json:"remove_keys"`
	RollbackScenarios   []RollbackPatchVector `json:"rollback_scenarios"`
	MalformedPatchDumps []MalformedDumpVector `json:"malformed_patch_dumps"`
}

type PatchOpSpec struct {
	Op       string  `json:"op"` // "put" or "delete"
	KeyHex   string  `json:"key_hex"`
	ValueHex *string `json:"value_hex,omitempty"`
}

type PatchDumpVector struct {
	Name        string        `json:"name"`
	Description string        `json:"description"`
	Ops         []PatchOpSpec `json:"ops"`
	OpCount     int           `json:"op_count"`
	DumpLen     int           `json:"dump_len"`
	DumpHex     string        `json:"dump_hex"`
	PatchHash   string        `json:"patch_hash"`
	DebugText   string        `json:"debug_text"`
}

type PrefixPatchVector struct {
	Name          string        `json:"name"`
	PrefixHex     string        `json:"prefix_hex"`
	InputOps      []PatchOpSpec `json:"input_ops"`
	OutputDumpHex string        `json:"output_dump_hex"`
	OutputHash    string        `json:"output_patch_hash"`
	OutputDebug   string        `json:"output_debug_text"`
}

type RemoveKeysVector struct {
	Name          string        `json:"name"`
	InputOps      []PatchOpSpec `json:"input_ops"`
	RemovedKeys   []string      `json:"removed_keys_hex"`
	OutputDumpHex string        `json:"output_dump_hex"`
	OutputHash    string        `json:"output_patch_hash"`
	OutputDebug   string        `json:"output_debug_text"`
}

type KVHexPair struct {
	KeyHex   string `json:"key_hex"`
	ValueHex string `json:"value_hex"`
}

type RollbackPatchVector struct {
	Name            string        `json:"name"`
	Description     string        `json:"description"`
	InitialDB       []KVHexPair   `json:"initial_db"`
	Mutations       []PatchOpSpec `json:"mutations"`
	ForwardDumpHex  string        `json:"forward_dump_hex"`
	ForwardHash     string        `json:"forward_patch_hash"`
	ForwardDebug    string        `json:"forward_debug_text"`
	RollbackDumpHex string        `json:"rollback_dump_hex"`
	RollbackHash    string        `json:"rollback_patch_hash"`
	RollbackDebug   string        `json:"rollback_debug_text"`
}

type MalformedDumpVector struct {
	Name        string  `json:"name"`
	Description string  `json:"description"`
	DumpHex     string  `json:"dump_hex"`
	Accepted    bool    `json:"accepted"`
	Error       *string `json:"error,omitempty"`
}

func makePatternBytes(length int, seed byte) []byte {
	out := make([]byte, length)
	for i := range out {
		out[i] = byte((int(seed) + i*31) & 0xff)
	}
	return out
}

func putOp(key, val []byte) PatchOpSpec {
	vh := toHex(val)
	return PatchOpSpec{Op: "put", KeyHex: toHex(key), ValueHex: &vh}
}

func delOp(key []byte) PatchOpSpec {
	return PatchOpSpec{Op: "delete", KeyHex: toHex(key)}
}

func buildPatchFromSpecs(ops []PatchOpSpec) *storage.Patch {
	p := storage.NewPatch()
	for _, op := range ops {
		k := mustHex(op.KeyHex)
		switch op.Op {
		case "put":
			v := mustHex(*op.ValueHex)
			p.Put(k, v)
		case "delete":
			p.Delete(k)
		default:
			panic(fmt.Sprintf("unknown patch op %q", op.Op))
		}
	}
	return p
}

// debugPatch renders a patch as one "key - value" or "key - DELETE" line per record.
func debugPatch(p *storage.Patch) string {
	var out strings.Builder
	mustNoErr(p.ForEach(func(k, v []byte, deleted bool) error {
		if deleted {
			fmt.Fprintf(&out, "%x - DELETE\n", k)
		} else {
			fmt.Fprintf(&out, "%x - %x\n", k, v)
		}
		return nil
	}))
	return out.String()
}

func makePatchDumpVector(name, desc string, ops []PatchOpSpec) PatchDumpVector {
	p := buildPatchFromSpecs(ops)
	dump := p.Dump()
	hash := p.PatchHash()
	dbg := debugPatch(p)

	// Verify roundtrip via storage.DecodePatch when non-empty (and observe empty behavior).
	if len(dump) > 0 {
		loaded, err := storage.DecodePatch(dump)
		if err != nil {
			panic(fmt.Sprintf("DecodePatch failed on valid patch %s: %v", name, err))
		}
		if !bytes.Equal(dump, loaded.Dump()) {
			panic(fmt.Sprintf("Patch dump roundtrip mismatch for %s", name))
		}
		if loaded.PatchHash() != hash {
			panic(fmt.Sprintf("PatchHash roundtrip mismatch for %s", name))
		}
		if debugPatch(loaded) != dbg {
			panic(fmt.Sprintf("debugPatch roundtrip mismatch for %s", name))
		}
	}

	return PatchDumpVector{
		Name:        name,
		Description: desc,
		Ops:         ops,
		OpCount:     p.Len(),
		DumpLen:     len(dump),
		DumpHex:     toHex(dump),
		PatchHash:   hash.String(),
		DebugText:   dbg,
	}
}

func generatePatchDB() *PatchDBVectors {
	out := &PatchDBVectors{
		Meta: makeMeta("patch_db"),
	}

	// 1. Direct storage.Patch.Dump() + PatchHash golden vectors
	out.Patches = append(out.Patches,
		makePatchDumpVector(
			"empty_patch",
			"Fresh empty Patch with 0 operations",
			[]PatchOpSpec{},
		),
		makePatchDumpVector(
			"single_put_empty_key_empty_val",
			"Put with 0-byte key and 0-byte value (uvarint(0)=0x00)",
			[]PatchOpSpec{putOp([]byte{}, []byte{})},
		),
		makePatchDumpVector(
			"single_put_1b_key_1b_val",
			"Put with 1-byte key and 1-byte value",
			[]PatchOpSpec{putOp([]byte{0x01}, []byte{0xab})},
		),
		makePatchDumpVector(
			"single_delete_empty_key",
			"Delete with 0-byte key (tag=0x00, uvarint(0)=0x00)",
			[]PatchOpSpec{delOp([]byte{})},
		),
		makePatchDumpVector(
			"single_delete_short_key",
			"Delete with 3-byte key (tag=0x00)",
			[]PatchOpSpec{delOp([]byte{0x0a, 0x0b, 0x0c})},
		),
		makePatchDumpVector(
			"put_overwrite_delete_sequence",
			"Put, overwrite same key, Delete, re-Put: storage.Patch keeps only the last write of each key",
			[]PatchOpSpec{
				putOp([]byte{0x01, 0x02}, []byte{0x10}),
				putOp([]byte{0x01, 0x02}, []byte{0x20, 0x30}),
				delOp([]byte{0x01, 0x02}),
				putOp([]byte{0x01, 0x02}, []byte{0x40}),
				delOp([]byte{0xff}),
			},
		),
		makePatchDumpVector(
			"reverse_key_order_preserved",
			"Two Puts in descending key order (storage.Patch dumps in ascending key order, so Dump and PatchHash equal ascending_key_order_preserved)",
			[]PatchOpSpec{
				putOp([]byte("z-key"), []byte("val-z")),
				putOp([]byte("a-key"), []byte("val-a")),
			},
		),
		makePatchDumpVector(
			"ascending_key_order_preserved",
			"Same two Puts in ascending key order",
			[]PatchOpSpec{
				putOp([]byte("a-key"), []byte("val-a")),
				putOp([]byte("z-key"), []byte("val-z")),
			},
		),
		// Multi-byte varint boundary lengths: 127 (1B), 128 (2B), 129 (2B), 16383 (2B), 16384 (3B)
		makePatchDumpVector(
			"varint_put_len_127",
			"Put with 127-byte key and 127-byte value (max 1-byte uvarint 0x7f)",
			[]PatchOpSpec{putOp(makePatternBytes(127, 0x11), makePatternBytes(127, 0x22))},
		),
		makePatchDumpVector(
			"varint_put_len_128",
			"Put with 128-byte key and 128-byte value (min 2-byte uvarint 0x80 0x01)",
			[]PatchOpSpec{putOp(makePatternBytes(128, 0x33), makePatternBytes(128, 0x44))},
		),
		makePatchDumpVector(
			"varint_put_len_129",
			"Put with 129-byte key and 129-byte value (2-byte uvarint 0x81 0x01)",
			[]PatchOpSpec{putOp(makePatternBytes(129, 0x55), makePatternBytes(129, 0x66))},
		),
		makePatchDumpVector(
			"varint_delete_len_127_and_128",
			"Deletes crossing the 1-byte/2-byte uvarint boundary (127B and 128B keys)",
			[]PatchOpSpec{
				delOp(makePatternBytes(127, 0x77)),
				delOp(makePatternBytes(128, 0x88)),
			},
		),
		makePatchDumpVector(
			"varint_put_len_16383",
			"Put with 16383-byte value and 32-byte key (max 2-byte uvarint 0xff 0x7f)",
			[]PatchOpSpec{putOp(makePatternBytes(32, 0x91), makePatternBytes(16383, 0x92))},
		),
		makePatchDumpVector(
			"varint_put_len_16384",
			"Put with 16384-byte value and 32-byte key (min 3-byte uvarint 0x80 0x80 0x01)",
			[]PatchOpSpec{putOp(makePatternBytes(32, 0xa1), makePatternBytes(16384, 0xa2))},
		),
		makePatchDumpVector(
			"varint_delete_len_16384",
			"Delete with 16384-byte key (min 3-byte uvarint 0x80 0x80 0x01)",
			[]PatchOpSpec{delOp(makePatternBytes(16384, 0xb1))},
		),
		makePatchDumpVector(
			"mixed_varint_puts_and_deletes",
			"Mixed batch combining 0B, 127B, 128B, and 300B Puts and Deletes",
			[]PatchOpSpec{
				putOp([]byte{0x84, 0x01}, []byte{}),
				delOp(makePatternBytes(128, 0xc1)),
				putOp(makePatternBytes(127, 0xc2), makePatternBytes(300, 0xc3)),
				putOp(makePatternBytes(128, 0xc4), makePatternBytes(128, 0xc5)),
				delOp([]byte{0x00}),
			},
		),
	)

	// 2. PrefixPatchValues
	prefixOps := []PatchOpSpec{
		putOp([]byte{0x01}, []byte{0xaa, 0xbb}),
		delOp([]byte{0x02}),
		putOp([]byte{0x03}, []byte{}),
	}
	// go-zenon-v1 has no PrefixPatchValues: the transformation (Put values gain the prefix,
	// Deletes stay) is applied here and only Dump and PatchHash come from storage.Patch.
	prefixed := storage.NewPatch()
	mustNoErr(buildPatchFromSpecs(prefixOps).ForEach(func(k, v []byte, deleted bool) error {
		if deleted {
			prefixed.Delete(k)
		} else {
			prefixed.Put(k, append([]byte{0x00}, v...))
		}
		return nil
	}))
	out.PrefixPatchValues = append(out.PrefixPatchValues, PrefixPatchVector{
		Name:          "prefix_zero_byte_enable_delete",
		PrefixHex:     "00",
		InputOps:      prefixOps,
		OutputDumpHex: toHex(prefixed.Dump()),
		OutputHash:    prefixed.PatchHash().String(),
		OutputDebug:   debugPatch(prefixed),
	})

	// 3. RemoveKeys
	rmOps := []PatchOpSpec{
		putOp([]byte{0x09, 0x09}, []byte{0x01}),
		putOp([]byte{0x01, 0x02, 0x03}, []byte{0x64}),
		delOp([]byte{0x09, 0x09}),
		delOp([]byte{0x01, 0x02, 0x03}),
		putOp([]byte{0x01, 0x02, 0x03}, []byte{0xc8}),
		putOp([]byte{0x09, 0x09}, []byte{0x02}),
	}
	filtered := buildPatchFromSpecs(rmOps).RemoveKeys([]byte{0x09, 0x09})
	out.RemoveKeys = append(out.RemoveKeys, RemoveKeysVector{
		Name:          "remove_key_0909",
		InputOps:      rmOps,
		RemovedKeys:   []string{"0909"},
		OutputDumpHex: toHex(filtered.Dump()),
		OutputHash:    filtered.PatchHash().String(),
		OutputDebug:   debugPatch(filtered),
	})

	// 4. FlatOverlay.Changes() + VersionedStore rollback patch
	{
		store := must(storage.NewVersionedStore(storage.NewMemEngine(), storage.DefaultVersionedOptions()))
		defer func() { mustNoErr(store.Close()) }()
		initPairs := []KVHexPair{
			{KeyHex: "010203", ValueHex: "64"},
			{KeyHex: "040102", ValueHex: "000701"},
			{KeyHex: "071f", ValueHex: "000701"},
		}
		initPatch := storage.NewPatch()
		for _, kv := range initPairs {
			initPatch.Put(mustHex(kv.KeyHex), mustHex(kv.ValueHex))
		}
		mustNoErr(store.Add(1, types.Hash{0x11}, initPatch))

		mutations := []PatchOpSpec{
			delOp([]byte{0x07, 0x1f}),
			delOp([]byte{0x04, 0x01, 0x02}),
			putOp([]byte{0x01, 0x02, 0x03}, []byte{0xc8}),
			putOp([]byte{0x04, 0x01, 0x02}, []byte{0x01, 0x02, 0x03, 0x04, 0x05, 0x06}),
			delOp([]byte{0x04, 0x01, 0x02}),
			putOp([]byte{0x09, 0xaa}, []byte{0xfe, 0xed}),
		}
		base := store.AcquireView()
		overlay := storage.NewFlatOverlay(base, nil, nil)
		for _, m := range mutations {
			if m.Op == "put" {
				overlay.Put(mustHex(m.KeyHex), mustHex(*m.ValueHex))
			} else {
				overlay.Delete(mustHex(m.KeyHex))
			}
		}
		fwd := overlay.Changes()
		base.Release()

		// Add(fwd) then Pop() must restore the initial key set exactly.
		before := dumpFrontier(store)
		mustNoErr(store.Add(2, types.Hash{0x22}, fwd))
		rb := must(store.GetRollbackPatch(2))
		mustNoErr(store.Pop())
		if dumpFrontier(store) != before {
			panic("Add(fwd) + Pop() did not restore the frontier state")
		}
		out.RollbackScenarios = append(out.RollbackScenarios, RollbackPatchVector{
			Name:            "memdb_snapshot_changes_and_rollback",
			Description:     "Overlay mutations collapse to ascending-key Changes() patch; the rollback patch restores existing keys and deletes newly inserted key 09aa",
			InitialDB:       initPairs,
			Mutations:       mutations,
			ForwardDumpHex:  toHex(fwd.Dump()),
			ForwardHash:     fwd.PatchHash().String(),
			ForwardDebug:    debugPatch(fwd),
			RollbackDumpHex: toHex(rb.Dump()),
			RollbackHash:    rb.PatchHash().String(),
			RollbackDebug:   debugPatch(rb),
		})
	}

	// 5. Malformed dump inputs for storage.DecodePatch
	// The dump format is a flat sequence of records with NO 12-byte header:
	//   Put:    0x01 || uvarint(len(k)) || k || uvarint(len(v)) || v
	//   Delete: 0x00 || uvarint(len(k)) || k
	malformed := []struct {
		name string
		desc string
		raw  []byte
	}{
		{"empty_bytes", "0 bytes (valid empty Patch with 0 records)", []byte{}},
		{"invalid_record_tag_0x02", "Unknown record type tag 0x02 (only 0x00 Delete and 0x01 Put are valid)", []byte{0x02, 0x01, 0xaa}},
		{"invalid_record_tag_0xff", "Unknown record type tag 0xff", []byte{0xff, 0x00}},
		{"truncated_put_missing_key_len", "Put tag 0x01 with no key length varint", []byte{0x01}},
		{"truncated_put_unterminated_varint", "Put tag 0x01 with unterminated key length varint 0x80", []byte{0x01, 0x80}},
		{"truncated_put_key_short", "Put declares 5-byte key but only 2 key bytes follow", []byte{0x01, 0x05, 0xaa, 0xbb}},
		{"truncated_put_missing_val_len", "Put has valid 1-byte key but no value length varint", []byte{0x01, 0x01, 0xaa}},
		{"truncated_put_val_short", "Put has 1-byte key and declares 4-byte value, but only 1 value byte follows", []byte{0x01, 0x01, 0xaa, 0x04, 0x11}},
		{"truncated_delete_missing_key_len", "Delete tag 0x00 with no key length varint", []byte{0x00}},
		{"truncated_delete_key_short", "Delete declares 3-byte key but only 1 key byte follows", []byte{0x00, 0x03, 0xaa}},
		{"valid_delete_then_bad_tag", "Valid Delete record followed by corrupt second record tag 0x02", []byte{0x00, 0x01, 0xaa, 0x02, 0x00}},
		{"varint_overflow_key_len", "Delete with 10-byte overflowing uvarint key length", []byte{0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02}},
	}
	for _, mc := range malformed {
		_, err := storage.DecodePatch(mc.raw)
		out.MalformedPatchDumps = append(out.MalformedPatchDumps, MalformedDumpVector{
			Name:        mc.name,
			Description: mc.desc,
			DumpHex:     toHex(mc.raw),
			Accepted:    err == nil,
			Error:       errStr(err),
		})
	}

	return out
}

// dumpFrontier renders every logical frontier key of store in ascending order.
func dumpFrontier(store *storage.VersionedStore) string {
	view := store.AcquireView()
	defer view.Release()
	it := must(view.NewIter(nil, nil))
	defer it.Close()
	var out strings.Builder
	for ok := it.First(); ok; ok = it.Next() {
		fmt.Fprintf(&out, "%x - %x\n", it.Key(), it.Value())
	}
	mustNoErr(it.Error())
	return out.String()
}
