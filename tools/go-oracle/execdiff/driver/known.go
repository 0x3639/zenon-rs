package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"fmt"
	"math"

	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/bridge"
)

// forCase changes the parameters for a known case that the usual ones cannot reach.
func (p *Profile) forCase(which string) {
	if which == "1.8" {
		p.Cfg.DefaultSoftDelayMomentum = math.MaxUint64 - 1
	}
}

// known drives the smallest chain that reaches a difference zenon-rs once had; ../README.md lists
// them. The nodes have to agree on every one.
func (w *World) known(which string) error {
	switch which {
	case "1.5":
		return w.doublingWorkPrice()
	case "1.8":
		return w.wrappingDelay()
	}
	s := &scen{World: w}
	if err := w.bootstrap(); err != nil {
		return err
	}
	u, k, ad, soft := w.k.Users, w.k, w.k.Admin, w.p_().DefaultSoftDelayMomentum
	n2, c1 := uint32(2), uint32(1)
	unwrap := func(z types.ZenonTokenStandard, a common.Uint256, tail string) unwrapRec {
		tx := types.Hash(sha3([]byte("known" + which)))
		h, err := bridge.UnwrapMessageHash(n2, c1, tx, 1, u[1].Address, tokAddr(z), a)
		must(err)
		s.x("", u[6], "bridge", "UnwrapToken", znn, zero, n2, c1, tx, uint32(1), u[1].Address, tokAddr(z), a, tssSign(k.Tss[0], h)+tail)
		return unwrapRec{tx, 1}
	}
	switch which {
	case "1.1": // RemoveTokenPair with the zero token standard, sent by anybody
		s.x("refused", u[0], "bridge", "RemoveTokenPair", znn, zero, n2, c1, types.ZeroTokenStandard, evm("any"))
	case "1.2a": // the pair stops being redeemable between UnwrapToken and Redeem
		s.x("ok", u[0], "bridge", "WrapToken", znn, coins(50), n2, c1, evm("dest"))
		r := unwrap(znn, coins(4), "")
		s.settle()
		s.twice(soft, ad, "bridge", "SetTokenPair", n2, c1, znn, tokAddr(znn), true, false, false, u256(100), uint32(100), uint32(2), "{}")
		s.x("not redeemable", u[7], "bridge", "Redeem", znn, zero, r.tx, r.idx)
	case "1.2b": // the pair gets another address between UnwrapToken and Redeem
		s.x("ok", u[0], "bridge", "WrapToken", znn, coins(50), n2, c1, evm("dest"))
		r := unwrap(znn, coins(4), "")
		s.settle()
		s.twice(soft, ad, "bridge", "SetTokenPair", n2, c1, znn, evm("moved"), true, true, false, u256(100), uint32(100), uint32(2), "{}")
		s.x("not found", u[7], "bridge", "Redeem", znn, zero, r.tx, r.idx)
	case "1.3": // an 89-byte signature confirmed by the momentum that activates DynamicPlasma (use D80)
		if s.height > 78 {
			return fmt.Errorf("harness: bootstrap ended at %d", s.height)
		}
		for s.fail == nil && s.height < 79 {
			s.go_(1)
		}
		unwrap(znn, coins(4), "\n")
	case "edge": // calls admitted without DynamicPlasma and confirmed by the momentum that activates it (use D80); must agree
		lock := sha256.Sum256([]byte("p"))
		var hl types.Hash
		for s.fail == nil && s.height < 79 {
			if s.height == 70 {
				hl = s.x("ok", u[0], "htlc", "Create", znn, coins(1), u[1].Address, int64(s.now)+5000, uint8(1), uint8(255), lock[:])
				s.x("ok", u[2], "stake", "Stake", znn, coins(10), int64(w.p_().StakeTimeUnitSec))
			}
			s.go_(1)
		}
		g := func(n int, dup bool) (l []types.Address) {
			for i := 0; i < n; i++ {
				l = append(l, types.Address{0, byte(i + 1), 7})
			}
			if dup {
				l[n-1] = l[0]
			}
			return
		}
		tup := func(z, q []uint32) []any {
			return []any{[]string{ztsLP.String(), ztsLP2.String()}, z, q, []common.Uint256{u256(1), u256(1)}}
		}
		n := uint32(1)<<31 + 5000 // two of these wrap to 10_000
		s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, tup([]uint32{n, n}, []uint32{5000, 5000})...)
		s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, tup([]uint32{5000, 5000}, []uint32{n, n})...)
		s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, tup([]uint32{4000, 6000}, []uint32{5000, 5000})...)
		for _, c := range []string{"bridge", "liquidity"} {
			s.x("", ad, c, "NominateGuardians", znn, zero, g(6, true))
			s.x("", ad, c, "NominateGuardians", znn, zero, g(31, false))
			s.x("", ad, c, "NominateGuardians", znn, zero, g(30, false))
			s.x("", ad, c, "NominateGuardians", znn, zero, g(4, false))
		}
		s.x("", ad, "bridge", "ChangeTssECDSAPubKey", znn, zero, tssPub(k.Tss[1]), "", "")
		s.x("", ad, "bridge", "ChangeTssECDSAPubKey", znn, zero, base64.StdEncoding.EncodeToString(append([]byte{2}, make([]byte, 32)...)), "", "")
		s.x("", ad, "bridge", "RemoveTokenPair", znn, zero, n2, c1, types.ZeroTokenStandard, evm("any"))
		s.x("", u[0], "bridge", "RemoveTokenPair", znn, zero, n2, c1, types.ZeroTokenStandard, evm("any"))
		s.x("", u[1], "htlc", "Unlock", znn, zero, hl, bytes.Repeat([]byte{1}, 300))
		s.go_(1)
		if s.fail == nil && !w.active('D') {
			return fmt.Errorf("harness: DynamicPlasma is not active at %d", s.height)
		}
		s.settle()
	default:
		return fmt.Errorf("harness: unknown case %q", which)
	}
	s.settle()
	s.settle()
	if s.fail != nil {
		return s.fail
	}
	s.report()
	return nil
}
