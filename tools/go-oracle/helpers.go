package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
)

const (
	upstreamRepo   = "github.com/zenon-network/go-zenon"
	upstreamBranch = "dev"
	upstreamCommit = "175f30560fa7347880f0c98cabb1ad27ba849f06"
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

// oracleT implements common.T for driving mock.NewMockZenon without testing.T.
type oracleT struct {
	name     string
	tempDirs []string
}

func newOracleT(name string) *oracleT {
	return &oracleT{name: name}
}

func (t *oracleT) Fatalf(format string, args ...interface{}) {
	panic(fmt.Sprintf("[oracle:%s] %s", t.name, fmt.Sprintf(format, args...)))
}

func (t *oracleT) TempDir() string {
	dir, err := os.MkdirTemp("", "go-oracle-"+t.name+"-*")
	if err != nil {
		panic(fmt.Sprintf("mkdirtemp: %v", err))
	}
	t.tempDirs = append(t.tempDirs, dir)
	return dir
}

func (t *oracleT) Cleanup() {
	for _, dir := range t.tempDirs {
		_ = os.RemoveAll(dir)
	}
	t.tempDirs = nil
}
