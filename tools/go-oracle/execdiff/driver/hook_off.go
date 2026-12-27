//go:build !hook

package main

import "github.com/0x3639/go-zenon-v1/internal/types"

func hookReset()                      {}
func hookTake() map[types.Hash]string { return nil }
