//go:build !hook

package main

import "github.com/zenon-network/go-zenon-v1/internal/types"

func hookReset()                      {}
func hookTake() map[types.Hash]string { return nil }
