package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"path/filepath"

	"github.com/0x3639/go-zenon-v1/internal/common"
)

const (
	upstreamRepo   = "github.com/0x3639/go-zenon-v1"
	upstreamBranch = "dev"
	upstreamCommit = "5bc3368fc87ada94394dfddb98320757bac3db65"
)

type VectorMeta struct {
	Generator      string `json:"generator"`
	UpstreamRepo   string `json:"upstream_repo"`
	UpstreamBranch string `json:"upstream_branch"`
	UpstreamCommit string `json:"upstream_commit"`
	Domain         string `json:"domain"`
}

func makeMeta(domain string) VectorMeta {
	return VectorMeta{
		Generator:      "tools/go-oracle",
		UpstreamRepo:   upstreamRepo,
		UpstreamBranch: upstreamBranch,
		UpstreamCommit: upstreamCommit,
		Domain:         domain,
	}
}

func toHex(b []byte) string {
	return hex.EncodeToString(b)
}

func mustHex(s string) []byte {
	b, err := hex.DecodeString(s)
	if err != nil {
		panic(fmt.Sprintf("invalid hex %q: %v", s, err))
	}
	return b
}

func mustJSONString(v interface{}) string {
	b, err := json.Marshal(v)
	if err != nil {
		panic(fmt.Sprintf("json.Marshal failed: %v", err))
	}
	return string(b)
}

func errStr(err error) *string {
	if err == nil {
		return nil
	}
	s := err.Error()
	return &s
}

func writeVectorJSON(outDir, filename string, payload interface{}) (int, error) {
	if err := os.MkdirAll(outDir, 0o755); err != nil {
		return 0, fmt.Errorf("mkdir %s: %w", outDir, err)
	}
	data, err := json.MarshalIndent(payload, "", "  ")
	if err != nil {
		return 0, fmt.Errorf("marshal %s: %w", filename, err)
	}
	data = append(data, '\n')
	fullPath := filepath.Join(outDir, filename)
	if err := os.WriteFile(fullPath, data, 0o644); err != nil {
		return 0, fmt.Errorf("write %s: %w", fullPath, err)
	}
	return len(data), nil
}

// must unwraps a (value, error) pair for fixtures that cannot fail.
func must[T any](v T, err error) T {
	if err != nil {
		panic(err)
	}
	return v
}

// mustNoErr panics when a fixture step that cannot fail returns an error.
func mustNoErr(err error) {
	if err != nil {
		panic(err)
	}
}

// leftPad32 returns b left-padded with zeros to 32 bytes.
func leftPad32(b []byte) []byte {
	if len(b) >= 32 {
		return b
	}
	out := make([]byte, 32)
	copy(out[32-len(b):], b)
	return out
}

// bigToU256 converts a non-negative *big.Int that fits into 256 bits.
func bigToU256(v *big.Int) common.Uint256 {
	u, outOfRange := common.FromBigIntWrap(v)
	if outOfRange {
		panic(fmt.Sprintf("value %s does not fit into uint256", v))
	}
	return u
}

// bigP255m1 returns 2^255 - 1, the largest amount the protocol accepts.
func bigP255m1() *big.Int {
	return new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 255), big.NewInt(1))
}
