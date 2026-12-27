//go:build hook

package main

import (
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
)

var hookM = map[types.Hash]string{}

func init() {
	supervisor.OnEmbeddedRollback = func(send *nom.AccountBlock, cause error) {
		if send != nil && cause != nil {
			hookM[send.Hash] = cause.Error()
		}
	}
}
func hookReset() { hookM = map[types.Hash]string{} }
func hookTake() map[types.Hash]string {
	m := hookM
	hookM = map[types.Hash]string{}
	return m
}
