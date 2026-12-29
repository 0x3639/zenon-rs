package main

import (
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"fmt"
	"strconv"
	"strings"

	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/crypto"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/vm/abi_common"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/accelerator"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/liquidity"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/pillar"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/ptlc"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/sentinel"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/stake"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

type htlcRec struct {
	id       types.Hash
	pre      []byte
	from, to *wallet.KeyPair
}
type ptlcRec struct {
	id        types.Hash
	typ, rtyp uint8
	key, rkey [32]byte
	from      *wallet.KeyPair
	dest      types.Address
	reclaim   bool
}
type unwrapRec struct {
	tx  types.Hash
	idx uint32
}

var (
	znn  = types.ZnnTokenStandard
	qsr  = types.QsrTokenStandard
	zero = common.ZeroUint256()
)

func (w *World) user() *wallet.KeyPair {
	users := w.k.Users
	if w.branches != nil {
		users = users[:len(users)-gossipers]
	}
	return users[w.rng.Intn(len(users))]
}

func (w *World) anyone() *wallet.KeyPair {
	f := w.k.funded()
	return f[w.rng.Intn(len(f))]
}
func (w *World) p(pct int) bool { return w.rng.Intn(100) < pct }
func (w *World) h32() (h [32]byte) {
	w.rng.Read(h[:])
	return
}
func (w *World) zts() types.ZenonTokenStandard {
	l := []types.ZenonTokenStandard{znn, qsr, ztsLP, ztsLP2, ztsWrap, ztsLiq}
	return l[w.rng.Intn(len(l))]
}
func (w *World) someAmount() common.Uint256 {
	switch w.rng.Intn(6) {
	case 0:
		return u256(1)
	case 1:
		return u256(uint64(w.rng.Int63n(1_000_000_000)))
	default:
		return coins(uint64(1 + w.rng.Intn(300)))
	}
}
func evm(tag string) string {
	h := crypto.Keccak256([]byte(tag))
	return fmt.Sprintf("0x%x", h[:20])
}

var evmTok = map[types.ZenonTokenStandard]string{}

func tokAddr(z types.ZenonTokenStandard) string { return evm("tok" + z.String()) }

func pointLock(typ uint8, key [32]byte) []byte {
	switch typ {
	case 0:
		pub, _, err := crypto.Ed25519KeyPairFromSeed(key[:])
		must(err)
		return pub
	case 1:
		c, err := crypto.ScalarBaseMultCompressed(key)
		must(err)
		return append([]byte(nil), c[1:]...)
	default:
		c, err := crypto.ScalarBaseMultCompressed(key)
		must(err)
		return append([]byte(nil), c[:]...)
	}
}

func witness(typ uint8, key [32]byte, msg [32]byte) []byte {
	switch typ {
	case 0:
		_, priv, err := crypto.Ed25519KeyPairFromSeed(key[:])
		must(err)
		s, err := crypto.SignEd25519(priv, msg[:])
		must(err)
		return s[:]
	case 1:
		var aux [32]byte
		s, err := crypto.SignBIP340(key[:], msg[:], aux[:])
		must(err)
		return s[:]
	default:
		return append([]byte(nil), key[:]...)
	}
}

func tssPub(k [32]byte) string {
	c, err := crypto.ScalarBaseMultCompressed(k)
	must(err)
	return base64.StdEncoding.EncodeToString(c[:])
}
func tssSign(k [32]byte, h types.Hash) string {
	s, err := crypto.SignRecoverable(h[:], k[:])
	must(err)
	return base64.StdEncoding.EncodeToString(s[:])
}

// curTss returns the active TSS key and nonce (falls back to key 0).
func (w *World) curTss() (int, *bridge.BridgeInfo) {
	var bi *bridge.BridgeInfo
	w.view(types.BridgeContract, func(c *rctx) { bi, _ = bridge.GetBridgeInfo(c) })
	if bi != nil {
		for i := range w.k.Tss {
			if tssPub(w.k.Tss[i]) == bi.CompressedTssECDSAPubKey {
				return i, bi
			}
		}
	}
	return 0, bi
}

func (w *World) keyFor(a types.Address) *wallet.KeyPair {
	if x := w.accts[a]; x != nil {
		return x.kp
	}
	return nil
}

func (w *World) bridgeAdmin() *wallet.KeyPair {
	_, bi := w.curTss()
	if bi != nil {
		if k := w.keyFor(bi.Administrator); k != nil {
			return k
		}
	}
	return w.k.Admin
}
func (w *World) liqAdmin() *wallet.KeyPair {
	k := w.k.Admin
	w.view(types.LiquidityContract, func(c *rctx) {
		if li, err := liquidity.GetLiquidityInfo(c); err == nil {
			if x := w.keyFor(li.Administrator); x != nil {
				k = x
			}
		}
	})
	return k
}

type op struct {
	name string
	wt   int
	fn   func(w *World)
}

func (w *World) mut(pct int) bool { return w.p(pct) }

func (w *World) stakeDur() int64 {
	u := w.p_().StakeTimeUnitSec
	if w.p(8) {
		return u + 1
	}
	return u * int64(1+w.rng.Intn(12))
}
func (w *World) p_() *common.ProtocolParamsConfig { return &w.p0().Cfg }
func (w *World) p0() *Profile                     { return w.prof }

func (w *World) pillarNames() (all []string, active []*pillar.PillarInfo) {
	w.view(types.PillarContract, func(c *rctx) {
		l, err := pillar.ListActivePillars(c)
		if err == nil {
			active = l
		}
	})
	for _, p := range active {
		all = append(all, p.Name)
	}
	if len(all) == 0 {
		all = []string{"pillar-1"}
	}
	return
}

func (w *World) guardAddrs(perm int) []types.Address {
	var g []types.Address
	n := 5
	if perm%3 == 2 {
		n = 6
	}
	for i := 0; i < n; i++ {
		g = append(g, w.k.Guards[(i+perm)%6].Address)
	}
	return g
}

var ops = []op{
	// plasma
	{"fuse", 6, func(w *World) {
		amt := coins(uint64(10 * (1 + w.rng.Intn(20))))
		z := qsr
		if w.p(10) {
			amt = u256(uint64(w.rng.Int63n(3_000_000_000)))
		}
		if w.p(5) {
			z = znn
		}
		w.call(w.user(), "plasma", "Fuse", z, amt, w.anyone().Address)
	}},
	{"cancelfuse", 6, func(w *World) {
		u := w.anyone()
		id := types.Hash(w.h32())
		w.view(types.PlasmaContract, func(c *rctx) {
			pre := plasma.FusionInfoOwnerPrefix(u.Address)
			it, err := c.NewStorageIter(pre[:])
			if err != nil {
				return
			}
			defer it.Close()
			var ids []types.Hash
			for ok := it.First(); ok; ok = it.Next() {
				k := it.Key()
				if len(k) >= 32 {
					ids = append(ids, types.Hash(k[len(k)-32:]))
				}
			}
			if len(ids) > 1 && !w.p(5) {
				id = ids[w.rng.Intn(len(ids))]
			}
		})
		if w.p(10) {
			u = w.user()
		}
		w.call(u, "plasma", "CancelFuse", znn, zero, id)
	}},
	{"setvars", 2, func(w *World) {
		from := w.k.Spork
		if w.p(20) {
			from = w.k.Comm
		}
		if w.p(10) {
			from = w.user()
		}
		max := uint64(2_100_000 + w.rng.Intn(40)*210_000)
		ft := max / uint64(2+w.rng.Intn(5))
		pt := (max - ft) / uint64(1+w.rng.Intn(5))
		if w.p(10) {
			max = uint64(w.rng.Intn(3_000_000))
		}
		w.call(from, "plasma", "SetVariables", znn, zero, max, ft, pt, uint8(1+w.rng.Intn(50)), uint8(1+w.rng.Intn(20)))
	}},
	{"setwork", 0, func(w *World) { // only with -pow
		target := []uint64{1, 5, 50, 500, 21_000}[w.rng.Intn(5)]
		w.setWorkPrice(w.k.Spork, target, uint8(1+w.rng.Intn(100)), uint8(1+w.rng.Intn(20)))
	}},
	// token
	{"issue", 4, func(w *World) {
		n := fmt.Sprintf("Tok%d", w.rng.Intn(1000))
		sup := coins(uint64(w.rng.Intn(5000)))
		mint := w.p(60)
		mx := sup
		if mint {
			mx, _ = sup.Add(coins(uint64(w.rng.Intn(5000))))
		}
		amt := coins(1)
		if w.p(5) {
			amt = coins(2)
		}
		if w.p(8) {
			n = "bad name!"
		}
		w.call(w.user(), "token", "IssueToken", znn, amt, n, strings.ToUpper(fmt.Sprintf("T%c%d", 'A'+w.rng.Intn(26), w.rng.Intn(99))), "zenon.network", sup, mx, uint8(w.rng.Intn(19)), mint, w.p(60), w.p(50))
	}},
	{"mint", 5, func(w *World) {
		from := w.k.Users[0]
		z := ztsLP
		if w.p(20) {
			from, z = w.user(), w.zts()
		}
		to := w.anyone().Address
		if w.p(8) {
			to = contracts[w.rng.Intn(len(contracts))].addr
		}
		a := w.someAmount()
		if w.p(5) {
			a = big2("8999999999999999999")
		}
		w.call(from, "token", "Mint", znn, zero, z, a, to)
	}},
	{"burn", 5, func(w *World) {
		w.call(w.user(), "token", "Burn", w.zts(), w.someAmount())
	}},
	{"updtoken", 1, func(w *World) {
		from := w.k.Users[0]
		z := ztsLP
		if w.p(50) {
			from, z = w.user(), w.zts()
		}
		w.call(from, "token", "UpdateToken", znn, zero, z, from.Address, w.p(85), w.p(60))
	}},
	// pillar
	{"delegate", 6, func(w *World) {
		all, _ := w.pillarNames()
		n := all[w.rng.Intn(len(all))]
		if w.p(5) {
			n = "nobody"
		}
		w.call(w.anyone(), "pillar", "Delegate", znn, zero, n)
	}},
	{"undelegate", 2, func(w *World) { w.call(w.anyone(), "pillar", "Undelegate", znn, zero) }},
	{"pdeposit", 3, func(w *World) {
		w.call(w.anyone(), "pillar", "DepositQsr", qsr, coins(uint64(10_000*(1+w.rng.Intn(20)))))
	}},
	{"pwithdraw", 1, func(w *World) { w.call(w.anyone(), "pillar", "WithdrawQsr", znn, zero) }},
	{"pregister", 3, func(w *World) {
		u := w.user()
		if w.p(80) {
			w.call(u, "pillar", "DepositQsr", qsr, coins(uint64(150_000+10_000*w.rng.Intn(8))))
		}
		prod := w.k.ProdX[w.rng.Intn(len(w.k.ProdX))].Address
		w.call(u, "pillar", "Register", znn, coins(15_000), fmt.Sprintf("np-%d", w.rng.Intn(12)), prod, w.anyone().Address, uint8(w.rng.Intn(105)), uint8(w.rng.Intn(105)))
	}},
	{"plegacy", 2, func(w *World) {
		u := w.user()
		i := w.rng.Intn(5)
		if w.p(80) {
			w.call(u, "pillar", "DepositQsr", qsr, coins(150_000))
		}
		signer := u.Address
		if w.p(10) {
			signer = w.user().Address
		}
		pk, sg, _ := signSwap(w.k.Swap[i], signer, !w.p(5))
		w.call(u, "pillar", "RegisterLegacy", znn, coins(15_000), fmt.Sprintf("leg-%d", w.rng.Intn(8)), w.k.ProdX[w.rng.Intn(len(w.k.ProdX))].Address, u.Address, uint8(w.rng.Intn(100)), uint8(w.rng.Intn(100)), pk, sg)
	}},
	{"pupdate", 3, func(w *World) {
		_, act := w.pillarNames()
		if len(act) == 0 {
			return
		}
		p := act[w.rng.Intn(len(act))]
		from := w.keyFor(p.StakeAddress)
		if from == nil || w.p(8) {
			from = w.user()
		}
		prod := p.BlockProducingAddress
		if w.p(30) {
			prod = w.k.ProdX[w.rng.Intn(len(w.k.ProdX))].Address
		}
		w.call(from, "pillar", "UpdatePillar", znn, zero, p.Name, prod, w.anyone().Address, uint8(w.rng.Intn(103)), uint8(w.rng.Intn(103)))
	}},
	{"prevoke", 2, func(w *World) {
		_, act := w.pillarNames()
		if len(act) <= 2 {
			return
		}
		p := act[w.rng.Intn(len(act))]
		from := w.keyFor(p.StakeAddress)
		if from == nil || w.p(8) {
			from = w.user()
		}
		w.call(from, "pillar", "Revoke", znn, zero, p.Name)
	}},
	{"collect", 8, func(w *World) {
		c := []string{"pillar", "stake", "sentinel", "liquidity"}[w.rng.Intn(4)]
		u := w.anyone()
		w.view(contractAddr(c), func(x *rctx) {
			for _, k := range w.k.funded() {
				if d, err := abi_common.GetRewardDeposit(x, k.Address); err == nil && (!d.Znn.IsZero() || !d.Qsr.IsZero()) && w.p(30) {
					u = k
				}
			}
		})
		w.call(u, c, "CollectReward", znn, zero)
	}},
	// sentinel
	{"sregister", 3, func(w *World) {
		u := w.anyone()
		if w.p(85) {
			w.call(u, "sentinel", "DepositQsr", qsr, coins(50_000))
		}
		w.call(u, "sentinel", "Register", znn, coins(5_000))
	}},
	{"sdeposit", 1, func(w *World) {
		w.call(w.anyone(), "sentinel", "DepositQsr", qsr, coins(uint64(1+w.rng.Intn(50_000))))
	}},
	{"swithdraw", 1, func(w *World) { w.call(w.anyone(), "sentinel", "WithdrawQsr", znn, zero) }},
	{"srevoke", 3, func(w *World) {
		u := w.anyone()
		w.view(types.SentinelContract, func(c *rctx) {
			l, _ := sentinel.ListSentinels(c)
			for _, s := range l {
				if k := w.keyFor(s.Owner); k != nil && s.RevokeTimestamp == 0 && w.p(50) {
					u = k
				}
			}
		})
		w.call(u, "sentinel", "Revoke", znn, zero)
	}},
	// stake
	{"stake", 5, func(w *World) {
		a := coins(uint64(1 + w.rng.Intn(400)))
		if w.p(6) {
			a = u256(99)
		}
		w.call(w.anyone(), "stake", "Stake", znn, a, w.stakeDur())
	}},
	{"stakecancel", 5, func(w *World) {
		u, id := w.anyone(), types.Hash(w.h32())
		w.view(types.StakeContract, func(c *rctx) {
			l, _ := stake.ListStakeEntries(c)
			if len(l) > 0 && !w.p(5) {
				e := l[w.rng.Intn(len(l))]
				if k := w.keyFor(e.StakeAddress); k != nil {
					u, id = k, e.Id
				}
			}
		})
		w.call(u, "stake", "Cancel", znn, zero, id)
	}},
	// swap
	{"swap", 2, func(w *World) {
		u := w.user()
		i := w.rng.Intn(len(w.k.Swap))
		signer := u.Address
		if w.p(10) {
			signer = w.user().Address
		}
		pk, sg, _ := signSwap(w.k.Swap[i], signer, w.p(5))
		if w.p(5) {
			sg = sg[:len(sg)-4]
		}
		w.call(u, "swap", "RetrieveAssets", znn, zero, pk, sg)
	}},
	// spork
	{"sporkcreate", 2, func(w *World) {
		from := w.k.Spork
		if w.p(40) {
			from = w.k.Comm
		}
		if w.p(10) {
			from = w.user()
		}
		n := fmt.Sprintf("sp-%d", w.rng.Intn(100))
		if w.p(10) {
			n = "abc"
		}
		w.call(from, "spork", "CreateSpork", znn, zero, n+"-name", "description")
	}},
	{"sporkactivate", 2, func(w *World) {
		from := w.k.Spork
		if w.p(40) {
			from = w.k.Comm
		}
		id := types.Hash(w.h32())
		w.view(types.SporkContract, func(c *rctx) {
			// Only harness-created sporks here: activating an unknown one stops both nodes by design.
			if w.liveSpork != 0 && !w.p(20) {
				id, _ = sporkDef(w.params, w.liveSpork)
			}
			if s, err := spork.GetSporkInfo(c, id); err == nil && s != nil && s.Activated && w.p(70) {
				id = types.Hash(w.h32())
			}
		})
		w.call(from, "spork", "ActivateSpork", znn, zero, id)
	}},
	// liquidity
	{"liqfund", 2, func(w *World) {
		from := w.k.Spork
		if w.p(10) {
			from = w.user()
		}
		w.call(from, "liquidity", "Fund", znn, zero, w.someAmount(), w.someAmount())
	}},
	{"liqburn", 2, func(w *World) { w.call(w.k.Spork, "liquidity", "BurnZnn", znn, zero, w.someAmount()) }},
	{"liqdonate", 2, func(w *World) { w.call(w.user(), "liquidity", "Donate", w.zts(), w.someAmount()) }},
	{"liqtuple", 2, func(w *World) {
		from := w.liqAdmin()
		if w.p(8) {
			from = w.user()
		}
		k := w.rng.Intn(3)
		send := func(w *World) {
			switch k {
			case 0:
				w.call(from, "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP.String(), ztsLP2.String()}, []uint32{3000, 7000}, []uint32{5000, 5000}, []common.Uint256{u256(1000), coins(1)})
			case 1:
				w.call(from, "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP.String()}, []uint32{10000}, []uint32{10000}, []common.Uint256{coins(2)})
			case 2:
				w.call(from, "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP2.String(), ztsWrap.String(), ztsLP.String()}, []uint32{1, 9998, 1}, []uint32{3333, 3333, 3334}, []common.Uint256{zero, u256(5), coins(1)})
			}
		}
		send(w)
		w.after(w.p_().DefaultSoftDelayMomentum+2, send)
	}},
	{"liqstake", 7, func(w *World) {
		z := []types.ZenonTokenStandard{ztsLP, ztsLP2, ztsWrap}[w.rng.Intn(3)]
		w.call(w.user(), "liquidity", "LiquidityStake", z, w.someAmount(), w.stakeDur())
	}},
	{"liqcancel", 5, func(w *World) {
		u, id := w.user(), types.Hash(w.h32())
		w.view(types.LiquidityContract, func(c *rctx) {
			l, _ := liquidity.ListLiquidityStakeEntries(c)
			if len(l) > 0 && !w.p(5) {
				e := l[w.rng.Intn(len(l))]
				if k := w.keyFor(e.StakeAddress); k != nil {
					u, id = k, e.Id
				}
			}
		})
		w.call(u, "liquidity", "CancelLiquidityStake", znn, zero, id)
	}},
	{"liqunlock", 1, func(w *World) {
		w.call(w.liqAdmin(), "liquidity", "UnlockLiquidityStakeEntries", ztsLP, zero)
	}},
	{"liqreward", 2, func(w *World) {
		from := w.liqAdmin()
		if w.p(10) {
			from = w.user()
		}
		a, b := w.someAmount(), w.someAmount()
		send := func(w *World) { w.call(from, "liquidity", "SetAdditionalReward", znn, zero, a, b) }
		send(w)
		w.after(w.p_().DefaultSoftDelayMomentum+2, send)
	}},
	{"liqhalt", 2, func(w *World) { w.call(w.liqAdmin(), "liquidity", "SetIsHalted", znn, zero, w.p(35)) }},
	{"liqadmin", 1, func(w *World) {
		w.adminChange("liquidity", w.liqAdmin())
	}},
	{"bradmin", 1, func(w *World) {
		w.adminChange("bridge", w.bridgeAdmin())
	}},
	{"emergency", 1, func(w *World) {
		if !w.p(12) {
			return
		}
		if w.p(50) {
			w.call(w.liqAdmin(), "liquidity", "Emergency", znn, zero)
		} else {
			w.call(w.bridgeAdmin(), "bridge", "Emergency", znn, zero)
		}
	}},
	{"propose", 4, func(w *World) {
		c := []string{"bridge", "liquidity"}[w.rng.Intn(2)]
		who := w.k.Guards[w.rng.Intn(6)]
		if w.p(5) {
			who = w.user()
		}
		to := w.k.Admin.Address
		if w.p(20) {
			to = w.k.Users[2].Address
		}
		w.call(who, c, "ProposeAdministrator", znn, zero, to)
	}},
	{"nominate", 1, func(w *World) {
		c := []string{"bridge", "liquidity"}[w.rng.Intn(2)]
		from := w.bridgeAdmin()
		if c == "liquidity" {
			from = w.liqAdmin()
		}
		g := w.guardAddrs(w.rng.Intn(6))
		send := func(w *World) { w.call(from, c, "NominateGuardians", znn, zero, g) }
		send(w)
		w.after(w.p_().DefaultAdministratorDelayMomentum+2, send)
	}},
	// accelerator
	{"donate", 2, func(w *World) { w.call(w.user(), "accelerator", "Donate", w.zts(), w.someAmount()) }},
	{"project", 3, func(w *World) {
		a := coins(1)
		if w.p(5) {
			a = coins(2)
		}
		zf := coins(uint64(w.rng.Intn(5000)))
		if w.p(5) {
			zf = coins(5001)
		}
		w.call(w.user(), "accelerator", "CreateProject", znn, a, fmt.Sprintf("proj-%d", w.rng.Intn(99)), "desc", "www.zenon.network", zf, coins(uint64(w.rng.Intn(50000))))
	}},
	{"vote", 14, func(w *World) {
		_, act := w.pillarNames()
		if len(act) == 0 {
			return
		}
		ids := w.votables()
		if len(ids) == 0 {
			return
		}
		id := ids[w.rng.Intn(len(ids))]
		v := uint8(0)
		if w.p(25) {
			v = uint8(1 + w.rng.Intn(2))
		}
		if w.p(3) {
			v = 9
		}
		for _, p := range act {
			if w.p(60) {
				continue
			}
			if w.p(60) {
				if k := w.keyFor(p.StakeAddress); k != nil {
					w.call(k, "accelerator", "VoteByName", znn, zero, id, p.Name, v)
				}
			} else if k := w.keyFor(p.BlockProducingAddress); k != nil {
				w.call(k, "accelerator", "VoteByProdAddress", znn, zero, id, v)
			}
		}
	}},
	{"phase", 5, func(w *World) {
		w.phaseOp(w.rng.Intn(3) == 0)
	}},
	// htlc
	{"hcreate", 6, func(w *World) {
		pre := make([]byte, w.rng.Intn(40))
		w.rng.Read(pre)
		ht := uint8(w.rng.Intn(2))
		var lock []byte
		if ht == 0 {
			h := crypto.SHA3256(pre)
			lock = h[:]
		} else {
			h := sha256.Sum256(pre)
			lock = h[:]
		}
		if w.p(4) {
			lock = lock[:31]
		}
		if w.p(3) {
			ht = 7
		}
		from, to := w.user(), w.anyone()
		exp := int64(w.now) + int64(20+10*w.rng.Intn(90))
		if id, ok := w.call(from, "htlc", "Create", w.zts(), w.someAmount(), to.Address, exp, ht, uint8(20+w.rng.Intn(30)), lock); ok {
			w.htlcs = append(w.htlcs, &htlcRec{id, pre, from, to})
			w.dlT(uint64(exp), func(w *World) {
				if w.p(50) {
					w.call(to, "htlc", "Unlock", znn, zero, id, pre)
				} else {
					w.call(from, "htlc", "Reclaim", znn, zero, id)
				}
			})
			w.dlT(uint64(int64(w.now)+10), func(w *World) { // creation exactly at the expiration time
				w.call(from, "htlc", "Create", znn, coins(1), to.Address, int64(w.now)+10, uint8(0), uint8(32), lock)
			})
		}
	}},
	{"hunlock", 6, func(w *World) {
		if len(w.htlcs) == 0 {
			return
		}
		h := w.htlcs[w.rng.Intn(len(w.htlcs))]
		pre, by := h.pre, h.to
		if w.p(10) {
			pre = []byte("wrong")
		}
		if w.p(25) {
			by = w.user()
		}
		w.call(by, "htlc", "Unlock", znn, zero, h.id, pre)
	}},
	{"hreclaim", 4, func(w *World) {
		if len(w.htlcs) == 0 {
			return
		}
		h := w.htlcs[w.rng.Intn(len(w.htlcs))]
		by := h.from
		if w.p(8) {
			by = w.user()
		}
		w.call(by, "htlc", "Reclaim", znn, zero, h.id)
	}},
	{"hproxy", 2, func(w *World) {
		m := "DenyProxyUnlock"
		if w.p(50) {
			m = "AllowProxyUnlock"
		}
		w.call(w.anyone(), "htlc", m, znn, zero)
	}},
	// ptlc
	{"pcreate", 7, func(w *World) { w.ptlcCreate(uint8(w.rng.Intn(3)), w.p(50), uint8(w.rng.Intn(3))) }},
	{"punlock", 6, func(w *World) { w.ptlcUnlock(false) }},
	{"pproxy", 4, func(w *World) { w.ptlcUnlock(true) }},
	{"preclaim", 4, func(w *World) {
		if len(w.ptlcs) == 0 {
			return
		}
		r := w.ptlcs[w.rng.Intn(len(w.ptlcs))]
		by := r.from
		if w.p(8) {
			by = w.user()
		}
		w.call(by, "ptlc", "Reclaim", znn, zero, r.id)
	}},
	{"preclaimsig", 4, func(w *World) { w.ptlcReclaimSig() }},
	// bridge
	{"wrap", 8, func(w *World) {
		cid := uint32(1)
		if w.p(5) {
			cid = 9
		}
		if id, ok := w.call(w.user(), "bridge", "WrapToken", w.zts(), w.someAmount(), uint32(2), cid, evm("dest")); ok {
			w.wraps = append(w.wraps, id)
		}
	}},
	{"updwrap", 7, func(w *World) { w.updateWrap() }},
	{"unwrap", 8, func(w *World) { w.unwrapOp() }},
	{"redeem", 8, func(w *World) {
		if len(w.unwraps) == 0 {
			return
		}
		r := w.unwraps[w.rng.Intn(len(w.unwraps))]
		w.call(w.user(), "bridge", "Redeem", znn, zero, r.tx, r.idx)
	}},
	{"revokeunwrap", 1, func(w *World) {
		if len(w.unwraps) == 0 {
			return
		}
		r := w.unwraps[w.rng.Intn(len(w.unwraps))]
		by := w.bridgeAdmin()
		if w.p(20) {
			by = w.user()
		}
		w.call(by, "bridge", "RevokeUnwrapRequest", znn, zero, r.tx, r.idx)
	}},
	{"halt", 1, func(w *World) {
		i, bi := w.curTss()
		if w.p(50) && bi != nil {
			h, err := bridge.HaltMessageHash(w.p0().Chain, bi.TssNonce)
			must(err)
			w.call(w.user(), "bridge", "Halt", znn, zero, tssSign(w.k.Tss[i], h))
		} else {
			w.call(w.bridgeAdmin(), "bridge", "Halt", znn, zero, "")
		}
	}},
	{"unhalt", 3, func(w *World) { w.call(w.bridgeAdmin(), "bridge", "Unhalt", znn, zero) }},
	{"tss", 2, func(w *World) { w.changeTss() }},
	{"keygen", 1, func(w *World) { w.call(w.bridgeAdmin(), "bridge", "SetAllowKeyGen", znn, zero, w.p(80)) }},
	{"orch", 1, func(w *World) {
		w.call(w.bridgeAdmin(), "bridge", "SetOrchestratorInfo", znn, zero, uint64(w.rng.Intn(20)), uint32(w.rng.Intn(20)), uint32(1+w.rng.Intn(5)), uint32(10))
	}},
	{"brmeta", 1, func(w *World) {
		m := `{"a":1}`
		if w.p(20) {
			m = "{"
		}
		w.call(w.bridgeAdmin(), "bridge", "SetBridgeMetadata", znn, zero, m)
	}},
	{"net", 1, func(w *World) {
		cid := uint32(1 + w.rng.Intn(3))
		if w.p(50) {
			w.call(w.bridgeAdmin(), "bridge", "SetNetwork", znn, zero, uint32(1+w.rng.Intn(3)), cid, "Net-name", evm("contract"), "{}")
		} else if w.p(40) && cid != 1 {
			w.call(w.bridgeAdmin(), "bridge", "RemoveNetwork", znn, zero, uint32(2), cid)
		} else {
			w.call(w.bridgeAdmin(), "bridge", "SetNetworkMetadata", znn, zero, uint32(2), cid, `{"m":[1,2]}`)
		}
	}},
	{"pair", 2, func(w *World) {
		z := w.zts()
		owned := z == ztsWrap
		if w.p(15) {
			owned = !owned
		}
		by := w.bridgeAdmin()
		fee, delay := uint32(w.rng.Intn(3000)), uint32(1+w.rng.Intn(6))
		br, rd := w.p(85), w.p(85)
		addr := tokAddr(z)
		if w.focus == "bridge" && w.p(25) { // pairs that share the token or the address with another one
			addr = tokAddr(w.zts())
		}
		send := func(w *World) {
			w.call(by, "bridge", "SetTokenPair", znn, zero, uint32(2), uint32(1), z, addr, br, rd, owned, u256(100), fee, delay, "{}")
		}
		send(w)
		w.after(w.p_().DefaultSoftDelayMomentum+2, send)
	}},
	{"rmpair", 1, func(w *World) {
		z := w.zts()
		w.call(w.bridgeAdmin(), "bridge", "RemoveTokenPair", znn, zero, uint32(2), uint32(1), z, tokAddr(z))
	}},
	{"misreceive", 1, func(w *World) {
		a, b := w.anyone(), w.anyone()
		if r := w.accts[b.Address].recv; len(r) > 0 && a.Address != b.Address {
			if w.submit(a.Address, &nom.AccountBlock{BlockType: nom.BlockTypeUserReceive, FromBlockHash: r[0]}, "misreceive") {
				w.accts[b.Address].recv = r[1:]
				if w.p(50) {
					w.submit(b.Address, &nom.AccountBlock{BlockType: nom.BlockTypeUserReceive, FromBlockHash: r[0]}, "receive-after-misreceive")
				}
			}
		}
	}},
	{"update", 1, func(w *World) { w.updatesNow() }},
	// plain transfers, unknown calls and odd payloads
	{"transfer", 5, func(w *World) {
		d := make([]byte, w.rng.Intn(60))
		w.rng.Read(d)
		w.raw(w.anyone(), w.anyone().Address, w.zts(), w.someAmount(), d, "transfer")
	}},
	{"odd", 4, func(w *World) {
		c := contracts[w.rng.Intn(len(contracts))]
		ms := c.abi().Methods
		if w.p(30) {
			d := make([]byte, w.rng.Intn(9))
			w.rng.Read(d)
			w.raw(w.user(), c.addr, w.zts(), w.someAmount(), d, "odd."+c.name)
			return
		}
		names := make([]string, 0, len(ms))
		for n := range ms {
			names = append(names, n)
		}
		sortStrings(names)
		m := ms[names[w.rng.Intn(len(names))]]
		id := m.Id()
		d := append([]byte(nil), id[:]...)
		for i := 0; i < len(m.Inputs); i++ {
			var x [32]byte
			if w.p(50) {
				binary.BigEndian.PutUint64(x[24:], uint64(w.rng.Intn(400)))
			}
			d = append(d, x[:]...)
		}
		w.raw(w.user(), c.addr, w.zts(), w.someAmount(), d, "odd."+c.name)
	}},
}

func contractAddr(n string) types.Address {
	for _, c := range contracts {
		if c.name == n {
			return c.addr
		}
	}
	panic(n)
}

func (w *World) after(n uint64, fn func(w *World)) {
	w.later = append(w.later, later{w.height + n, fn})
}

func (w *World) runLater() {
	var keep []later
	due := w.later
	w.later = nil
	for _, l := range due {
		if l.h <= w.height {
			l.fn(w)
		} else {
			keep = append(keep, l)
		}
	}
	w.later = append(keep, w.later...)
}

type later struct {
	h  uint64
	fn func(w *World)
}

func (w *World) adminChange(c string, from *wallet.KeyPair) {
	to := w.k.Users[2].Address
	if from.Address == to || w.p(40) {
		to = w.k.Admin.Address
	}
	send := func(w *World) { w.call(from, c, "ChangeAdministrator", znn, zero, to) }
	send(w)
	w.after(w.p_().DefaultAdministratorDelayMomentum+2, send)
}

func (w *World) votables() []types.Hash {
	var ids []types.Hash
	w.view(types.AcceleratorContract, func(c *rctx) {
		l, err := accelerator.ListProjects(c)
		if err != nil {
			return
		}
		for _, p := range l {
			if p.Status == accelerator.StatusVoting {
				ids = append(ids, p.Id)
			}
			if p.Status == accelerator.StatusActive && len(p.PhaseIds) > 0 {
				ids = append(ids, p.PhaseIds[len(p.PhaseIds)-1])
			}
		}
		if len(l) > 0 && w.p(5) {
			ids = append(ids, l[w.rng.Intn(len(l))].Id)
		}
	})
	return ids
}

func (w *World) phaseOp(upd bool) {
	w.view(types.AcceleratorContract, func(c *rctx) {
		l, _ := accelerator.ListProjects(c)
		if len(l) == 0 {
			return
		}
		p := l[w.rng.Intn(len(l))]
		for _, x := range l {
			if x.Status == accelerator.StatusActive && w.p(60) {
				p = x
			}
		}
		by := w.keyFor(p.Owner)
		if by == nil || w.p(6) {
			by = w.user()
		}
		m := "AddPhase"
		if upd {
			m = "UpdatePhase"
		}
		third := func(v common.Uint256) common.Uint256 {
			q, _, _ := v.DivMod(u256(uint64(1 + w.rng.Intn(4))))
			if w.p(5) {
				q, _ = v.Add(u256(1))
			}
			return q
		}
		w.call(by, "accelerator", m, znn, zero, p.Id, "phase-x", "phase desc", "www.zenon.network", third(p.ZnnFundsNeeded), third(p.QsrFundsNeeded))
	})
}

func (w *World) ptlcCreate(typ uint8, withReclaim bool, rtyp uint8) {
	from := w.user()
	key, rkey := w.h32(), w.h32()
	lock := pointLock(typ, key)
	if w.p(4) {
		lock[0] ^= 0x55
	}
	dest := w.anyone().Address
	if typ != 2 && w.p(30) {
		dest = types.ZeroAddress
	}
	if w.p(3) {
		dest = types.TokenContract
	}
	exp := int64(w.now) + int64(30+10*w.rng.Intn(90))
	rec := &ptlcRec{typ: typ, rtyp: rtyp, key: key, rkey: rkey, from: from, dest: dest, reclaim: withReclaim}
	var ok bool
	if withReclaim {
		rec.id, ok = w.call(from, "ptlc", "CreateWithReclaimLock", w.zts(), w.someAmount(), exp, typ, lock, dest, rtyp, pointLock(rtyp, rkey))
	} else {
		rec.id, ok = w.call(from, "ptlc", "Create", w.zts(), w.someAmount(), exp, typ, lock, dest)
	}
	if ok {
		w.ptlcs = append(w.ptlcs, rec)
		w.dlT(uint64(exp), func(w *World) { w.ptlcAt(rec) })
	}
}

func (w *World) ptlcUnlock(proxy bool) {
	if len(w.ptlcs) == 0 {
		return
	}
	r := w.ptlcs[w.rng.Intn(len(w.ptlcs))]
	dest := r.dest
	if dest == types.ZeroAddress {
		dest = w.user().Address
	}
	key := r.key
	if w.p(8) {
		key = w.h32()
	}
	msg := ptlc.UnlockMessageHash(w.p0().Chain, r.typ, r.id, dest)
	if proxy {
		if w.p(5) {
			dest = w.user().Address
		}
		w.call(w.user(), "ptlc", "ProxyUnlock", znn, zero, r.id, dest, witness(r.typ, key, msg))
		return
	}
	by := w.keyFor(dest)
	if by == nil || w.p(6) {
		by = w.user()
	}
	w.call(by, "ptlc", "Unlock", znn, zero, r.id, witness(r.typ, key, msg))
}

// ptlcAt unlocks or reclaims one entry at its expiration time.
func (w *World) ptlcAt(r *ptlcRec) {
	if w.p(50) {
		dest := r.dest
		if dest == types.ZeroAddress {
			dest = w.k.Users[1].Address
		}
		msg := ptlc.UnlockMessageHash(w.p0().Chain, r.typ, r.id, dest)
		w.call(w.user(), "ptlc", "ProxyUnlock", znn, zero, r.id, dest, witness(r.typ, r.key, msg))
		return
	}
	w.call(r.from, "ptlc", "Reclaim", znn, zero, r.id)
	if r.reclaim {
		var info *ptlc.PtlcInfo
		w.view(types.PtlcContract, func(c *rctx) { info, _ = ptlc.GetPtlcInfo(c, r.id) })
		if info != nil {
			w.call(r.from, "ptlc", "ReclaimWithSignature", znn, zero, r.id, witness(r.rtyp, r.rkey, ptlc.ReclaimMessageHash(w.p0().Chain, r.rtyp, info)))
		}
	}
}

func (w *World) ptlcReclaimSig() {
	if len(w.ptlcs) == 0 {
		return
	}
	r := w.ptlcs[w.rng.Intn(len(w.ptlcs))]
	for i := 0; i < 5 && !r.reclaim; i++ {
		r = w.ptlcs[w.rng.Intn(len(w.ptlcs))]
	}
	var info *ptlc.PtlcInfo
	w.view(types.PtlcContract, func(c *rctx) { info, _ = ptlc.GetPtlcInfo(c, r.id) })
	if info == nil {
		info = &ptlc.PtlcInfo{Id: r.id}
	}
	key := r.rkey
	if w.p(8) {
		key = w.h32()
	}
	by := r.from
	if w.p(6) {
		by = w.user()
	}
	w.call(by, "ptlc", "ReclaimWithSignature", znn, zero, r.id, witness(r.rtyp, key, ptlc.ReclaimMessageHash(w.p0().Chain, r.rtyp, info)))
}

func (w *World) updateWrap() {
	if len(w.wraps) == 0 {
		return
	}
	id := w.wraps[w.rng.Intn(len(w.wraps))]
	i, _ := w.curTss()
	sg := ""
	w.view(types.BridgeContract, func(c *rctx) {
		req, err := bridge.GetWrapTokenRequestById(c, id)
		if err != nil || req == nil {
			return
		}
		net, err := bridge.GetNetworkInfo(c, req.NetworkClass, req.ChainId)
		if err != nil {
			return
		}
		h, err := bridge.WrapMessageHash(net, req)
		if err != nil {
			return
		}
		sg = tssSign(w.k.Tss[i], h)
	})
	if w.p(10) {
		sg = tssSign(w.k.Tss[(i+1)%len(w.k.Tss)], types.Hash(w.h32()))
	}
	w.call(w.user(), "bridge", "UpdateWrapRequest", znn, zero, id, sg)
}

func (w *World) unwrapOp() {
	z := w.zts()
	tx := types.Hash(w.h32())
	idx := uint32(w.rng.Intn(4))
	if len(w.unwraps) > 0 && w.p(8) {
		r := w.unwraps[w.rng.Intn(len(w.unwraps))]
		tx, idx = r.tx, r.idx
	}
	to := w.anyone().Address
	if w.p(5) {
		to = types.TokenContract
	}
	amt := w.someAmount()
	ta := tokAddr(z)
	if w.p(15) {
		ta = "0x" + strings.ToUpper(ta[2:])
	}
	i, _ := w.curTss()
	h, err := bridge.UnwrapMessageHash(2, 1, tx, idx, to, ta, amt)
	must(err)
	sg := tssSign(w.k.Tss[i], h)
	if w.p(5) {
		sg = tssSign(w.k.Tss[(i+1)%len(w.k.Tss)], h)
	}
	if _, ok := w.call(w.user(), "bridge", "UnwrapToken", znn, zero, uint32(2), uint32(1), tx, idx, to, ta, amt, sg); ok {
		w.unwraps = append(w.unwraps, unwrapRec{tx, idx})
	}
}

func (w *World) changeTss() {
	i, bi := w.curTss()
	if bi == nil {
		return
	}
	j := (i + 1 + w.rng.Intn(3)) % len(w.k.Tss)
	pub := tssPub(w.k.Tss[j])
	raw, _ := base64.StdEncoding.DecodeString(pub)
	if w.p(50) {
		send := func(w *World) { w.call(w.bridgeAdmin(), "bridge", "ChangeTssECDSAPubKey", znn, zero, pub, "", "") }
		send(w)
		w.after(w.p_().DefaultSoftDelayMomentum+2, send)
		return
	}
	h, err := bridge.ChangeTssMessageHash(w.p0().Chain, bi.TssNonce, raw)
	must(err)
	w.call(w.user(), "bridge", "ChangeTssECDSAPubKey", znn, zero, pub, tssSign(w.k.Tss[i], h), tssSign(w.k.Tss[j], h))
}

// focusSets give a run other weights, so that long call sequences on a few contracts succeed.
var focusSets = map[string]string{
	"bridge":  "wrap 10 updwrap 8 unwrap 25 redeem 30 revokeunwrap 3 pair 12 rmpair 2 net 1 tss 1 transfer 2 burn 2 issue 1 mint 2",
	"rewards": "delegate 8 undelegate 2 pdeposit 4 pwithdraw 1 pregister 5 plegacy 3 pupdate 6 prevoke 3 collect 10 sdeposit 4 swithdraw 1 sregister 5 srevoke 4 stake 9 stakecancel 7 liqtuple 1 liqstake 9 liqcancel 6 liqreward 2 donate 1 transfer 4 update 2",
	"govern":  "project 5 vote 30 phase 10 donate 2 nominate 3 propose 8 liqadmin 2 bradmin 2 emergency 1 halt 1 unhalt 4 tss 2 keygen 2 liqtuple 2 liqreward 2 liqhalt 3 liqunlock 2 setvars 3 pupdate 2 prevoke 1 pregister 2 update 2 liqfund 2",
}

func (w *World) weight(o op) int {
	switch {
	case o.name == "setwork":
		return w.powShare / 10
	case o.name == "sporkactivate" && w.branches != nil && w.liveSpork != 0:
		return 0 // only some branches have the spork
	}
	if w.focus == "" {
		return o.wt
	}
	f := strings.Fields(focusSets[w.focus])
	for i := 0; i+1 < len(f); i += 2 {
		if f[i] == o.name {
			n, err := strconv.Atoi(f[i+1])
			must(err)
			return n
		}
	}
	return 0
}

func (w *World) randomOp() {
	tot := 0
	for _, o := range ops {
		tot += w.weight(o)
	}
	x := w.rng.Intn(tot)
	for _, o := range ops {
		if wt := w.weight(o); x < wt {
			o.fn(w)
			return
		} else {
			x -= wt
		}
	}
}

var _ = nom.BlockTypeUserSend
