package rpc_test

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"unicode"
)

// vecLetterCase holds what Go's strings.ToLower and strings.EqualFold do to every letter.
type vecLetterCase struct {
	Source  string `json:"source"`
	Unicode string `json:"unicode"`
	// Lower lists every letter that has a lower case, each followed by it.
	Lower []string `json:"lower"`
	// Fold lists the letters that are equal to others, each together with those.
	Fold []string `json:"fold"`
}

func TestWriteRPCLetterCaseVectors(t *testing.T) {
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	file := vecLetterCase{Source: os.Getenv("RPC_VECTORS_SOURCE"), Unicode: unicode.Version}
	for r := rune(0); r <= unicode.MaxRune; r++ {
		if 0xd800 <= r && r < 0xe000 {
			continue
		}
		if lower := strings.ToLower(string(r)); lower != string(r) {
			file.Lower = append(file.Lower, string(r)+lower)
		}
		equal := []rune{r}
		for next := unicode.SimpleFold(r); next != r; next = unicode.SimpleFold(next) {
			equal = append(equal, next)
		}
		if slices.Min(equal) != r || len(equal) == 1 {
			continue
		}
		for _, other := range equal {
			if !strings.EqualFold(string(r), string(other)) {
				t.Errorf("%q and %q", r, other)
			}
		}
		slices.Sort(equal)
		file.Fold = append(file.Fold, string(equal))
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	vecOK(t, enc.Encode(file))
	vecOK(t, os.WriteFile(filepath.Join(dir, "rpc_v1_letter_case.json"), buf.Bytes(), 0o644))
}
