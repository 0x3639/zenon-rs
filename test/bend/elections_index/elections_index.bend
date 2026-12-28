import Base

# A formal model of Zenon v2's incremental DelegationIndex, Consensus Election
# Algorithm (GoRandV1 Perm), Points / EndHash continuity (B11 #6) & 0-loop epoch
# delegation lookup, and FinalityWatermark reorg clamping matching
# go-zenon@175f3056:
#   - chain/momentum/embedded.go (ComputePillarDelegations)
#   - crates/zenon-chain/src/indexes/delegation_index.rs (DelegationIndex)
#   - common/types/pillar_delegation.go (SortPDByWeight / SortPDDByWeight)
#   - consensus/election_algorithm.go & election.go & go_rand.rs (Perm i=0 tap)
#   - consensus/storage/point.go & consensus/points.go & consensus/api.go
#   - protocol/chain_bridge.go:483 (exact > 30 reorg cap) & FinalityWatermark

# =============================================================================
# 0. Canonical Ascending-Key Maps, Lists & Basic Nat Helpers
# =============================================================================

type NatEntry is Data:
  NatEntry{key: Nat, val: Nat}

def MaybeNat.is_none(+m: Maybe<&2, Nat>) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{_}:
      False{}

def MaybeNat.eq(+a: Maybe<&2, Nat>, +b: Maybe<&2, Nat>) -> Bool:
  match a b:
    case None{} None{}:
      True{}
    case Some{va} Some{vb}:
      Nat.is_eq(va, vb)
    case _ _:
      False{}

def NatMap.get_pick(+c: Cmp, +v: Nat, +rest: Maybe<&2, Nat>) -> Maybe<&2, Nat>:
  match c:
    case LT{}:
      None{}
    case EQ{}:
      Some{v}
    case GT{}:
      rest

def NatMap.get(+m: +List<NatEntry>, +k: Nat) -> Maybe<&2, Nat>:
  match m:
    case Nil{}:
      None{}
    case Con{NatEntry{ek, ev}, t}:
      NatMap.get_pick(Nat.cmp(k, ek), ev, NatMap.get(t, k))

def NatMap.get_or_zero.go(+m: Maybe<&2, Nat>) -> Nat:
  match m:
    case None{}:
      0n
    case Some{v}:
      v

def NatMap.get_or_zero(+m: +List<NatEntry>, +k: Nat) -> Nat:
  NatMap.get_or_zero.go(NatMap.get(m, k))

def NatMap.set_pick(+c: Cmp, +k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<NatEntry>, +rec: +List<NatEntry>) -> +List<NatEntry>:
  match c:
    case LT{}:
      Con{NatEntry{k, v}, Con{NatEntry{ek, ev}, t}}
    case EQ{}:
      Con{NatEntry{ek, v}, t}
    case GT{}:
      Con{NatEntry{ek, ev}, rec}

def NatMap.set(+m: +List<NatEntry>, +k: Nat, +v: Nat) -> +List<NatEntry>:
  match m:
    case Nil{}:
      [NatEntry{k, v}]
    case Con{NatEntry{ek, ev}, t}:
      NatMap.set_pick(Nat.cmp(k, ek), k, v, ek, ev, t, NatMap.set(t, k, v))

def NatMap.del_pick(+c: Cmp, +ek: Nat, +ev: Nat, +t: +List<NatEntry>, +rec: +List<NatEntry>) -> +List<NatEntry>:
  match c:
    case LT{}:
      Con{NatEntry{ek, ev}, t}
    case EQ{}:
      t
    case GT{}:
      Con{NatEntry{ek, ev}, rec}

def NatMap.del(+m: +List<NatEntry>, +k: Nat) -> +List<NatEntry>:
  match m:
    case Nil{}:
      Nil{}
    case Con{NatEntry{ek, ev}, t}:
      NatMap.del_pick(Nat.cmp(k, ek), ek, ev, t, NatMap.del(t, k))

def NatMap.set_opt(+m: +List<NatEntry>, +k: Nat, +ov: Maybe<&2, Nat>) -> +List<NatEntry>:
  match ov:
    case None{}:
      NatMap.del(m, k)
    case Some{v}:
      NatMap.set(m, k, v)

def NatMap.set_nonzero(+m: +List<NatEntry>, +k: Nat, +v: Nat) -> +List<NatEntry>:
  Bool.pick(+List<NatEntry>, Nat.is_eq(v, 0n), NatMap.del(m, k), NatMap.set(m, k, v))

def NatMap.keys_gt(+m: +List<NatEntry>, +lo: Nat) -> Bool:
  match m:
    case Nil{}:
      True{}
    case Con{NatEntry{ek, _}, t}:
      Bool.and(Nat.is_gt(ek, lo), NatMap.keys_gt(t, ek))

def NatMap.sorted(+m: +List<NatEntry>) -> Bool:
  match m:
    case Nil{}:
      True{}
    case Con{NatEntry{ek, _}, t}:
      NatMap.keys_gt(t, ek)

def NatMap.all_nonzero(+m: +List<NatEntry>) -> Bool:
  match m:
    case Nil{}:
      True{}
    case Con{NatEntry{_, ev}, t}:
      Bool.and(Nat.is_gt(ev, 0n), NatMap.all_nonzero(t))

def NatMap.sum_vals(+m: +List<NatEntry>) -> Nat:
  match m:
    case Nil{}:
      0n
    case Con{NatEntry{_, ev}, t}:
      Nat.add(ev, NatMap.sum_vals(t))

def NatMap.eq(+a: +List<NatEntry>, +b: +List<NatEntry>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{NatEntry{ka, va}, ta} Con{NatEntry{kb, vb}, tb}:
      Bool.and(Nat.is_eq(ka, kb), Bool.and(Nat.is_eq(va, vb), NatMap.eq(ta, tb)))
    case _ _:
      False{}

def NatList.len(+xs: +List<Nat>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+NatList.len(t)

def NatList.get_or_zero(+xs: +List<Nat>, +idx: Nat) -> Nat:
  match xs idx:
    case Nil{} _:
      0n
    case Con{h, _} 0n:
      h
    case Con{_, t} 1n+ip:
      NatList.get_or_zero(t, ip)

def NatList.set(+xs: +List<Nat>, +idx: Nat, +v: Nat) -> +List<Nat>:
  match xs idx:
    case Nil{} _:
      Nil{}
    case Con{_, t} 0n:
      Con{v, t}
    case Con{h, t} 1n+ip:
      Con{h, NatList.set(t, ip, v)}

def NatList.snoc(+xs: +List<Nat>, +v: Nat) -> +List<Nat>:
  match xs:
    case Nil{}:
      [v]
    case Con{h, t}:
      Con{h, NatList.snoc(t, v)}

def NatList.take(+xs: +List<Nat>, +n: Nat) -> +List<Nat>:
  match xs n:
    case _ 0n:
      Nil{}
    case Nil{} 1n+_:
      Nil{}
    case Con{h, t} 1n+np:
      Con{h, NatList.take(t, np)}

def NatList.drop(+xs: +List<Nat>, +n: Nat) -> +List<Nat>:
  match xs n:
    case ys 0n:
      ys
    case Nil{} 1n+_:
      Nil{}
    case Con{_, t} 1n+np:
      NatList.drop(t, np)

def NatList.contains(+xs: +List<Nat>, +k: Nat) -> Bool:
  match xs:
    case Nil{}:
      False{}
    case Con{h, t}:
      Bool.or(Nat.is_eq(h, k), NatList.contains(t, k))

def NatList.all_unique(+xs: +List<Nat>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(Bool.not(NatList.contains(t, h)), NatList.all_unique(t))

def NatList.all_lt(+xs: +List<Nat>, +bound: Nat) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(Nat.is_lt(h, bound), NatList.all_lt(t, bound))

def NatList.disjoint(+xs: +List<Nat>, +ys: +List<Nat>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(Bool.not(NatList.contains(ys, h)), NatList.disjoint(t, ys))

def NatUtil.min(+a: Nat, +b: Nat) -> Nat:
  Bool.pick(Nat, Nat.is_le(a, b), a, b)

def NatUtil.max(+a: Nat, +b: Nat) -> Nat:
  Bool.pick(Nat, Nat.is_ge(a, b), a, b)

# =============================================================================
# 1. Incremental DelegationIndex vs Full-State Scan (ComputePillarDelegations)
# =============================================================================

type PillarRec is Data:
  PillarRec{name: Nat, producer: Nat, revoke_time: Nat}

type PillarDeleg is Data:
  PillarDeleg{name: Nat, producer: Nat, weight: Nat}

def PillarDeleg.name_of(+p: PillarDeleg) -> Nat:
  match p:
    case PillarDeleg{n, _, _}:
      n

def PillarDeleg.eq(+a: PillarDeleg, +b: PillarDeleg) -> Bool:
  match a b:
    case PillarDeleg{na, pa, wa} PillarDeleg{nb, pb, wb}:
      Bool.and(Nat.is_eq(na, nb), Bool.and(Nat.is_eq(pa, pb), Nat.is_eq(wa, wb)))

# Go SortPDByWeight.Less / SortPDDByWeight.Less (pillar_delegation.go:64-92):
# descending by weight, ties broken by ascending name.
def PillarDeleg.less(+a: PillarDeleg, +b: PillarDeleg) -> Bool:
  match a b:
    case PillarDeleg{na, _, wa} PillarDeleg{nb, _, wb}:
      Bool.or(Nat.is_gt(wa, wb), Bool.and(Nat.is_eq(wa, wb), Nat.is_lt(na, nb)))

def SortPD.insert(+x: PillarDeleg, +xs: +List<PillarDeleg>) -> +List<PillarDeleg>:
  match xs:
    case Nil{}:
      [x]
    case Con{h, t}:
      Bool.pick(+List<PillarDeleg>, PillarDeleg.less(h, x), Con{h, SortPD.insert(x, t)}, Con{x, Con{h, t}})

def SortPD.sort(+xs: +List<PillarDeleg>) -> +List<PillarDeleg>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{h, t}:
      SortPD.insert(h, SortPD.sort(t))

def SortPD.len(+xs: +List<PillarDeleg>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+SortPD.len(t)

def SortPD.eq(+a: +List<PillarDeleg>, +b: +List<PillarDeleg>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{ha, ta} Con{hb, tb}:
      Bool.and(PillarDeleg.eq(ha, hb), SortPD.eq(ta, tb))
    case _ _:
      False{}

# Independent ordering specification (does NOT call PillarDeleg.less):
# weight non-increasing, and on equal weight name non-decreasing.
def SortPD.spec_pair(+a: PillarDeleg, +b: PillarDeleg) -> Bool:
  match a b:
    case PillarDeleg{na, _, wa} PillarDeleg{nb, _, wb}:
      Bool.or(Nat.is_gt(wa, wb), Bool.and(Nat.is_eq(wa, wb), Nat.is_le(na, nb)))

def SortPD.spec_ordered_from(+xs: +List<PillarDeleg>, +prev: PillarDeleg) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(SortPD.spec_pair(prev, h), SortPD.spec_ordered_from(t, h))

def SortPD.spec_ordered(+xs: +List<PillarDeleg>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      SortPD.spec_ordered_from(t, h)

def PDList.take(+xs: +List<PillarDeleg>, +n: Nat) -> +List<PillarDeleg>:
  match xs n:
    case _ 0n:
      Nil{}
    case Nil{} 1n+_:
      Nil{}
    case Con{h, t} 1n+np:
      Con{h, PDList.take(t, np)}

def PDList.drop(+xs: +List<PillarDeleg>, +n: Nat) -> +List<PillarDeleg>:
  match xs n:
    case ys 0n:
      ys
    case Nil{} 1n+_:
      Nil{}
    case Con{_, t} 1n+np:
      PDList.drop(t, np)

def PDList.append(+xs: +List<PillarDeleg>, +ys: +List<PillarDeleg>) -> +List<PillarDeleg>:
  match xs:
    case Nil{}:
      ys
    case Con{h, t}:
      Con{h, PDList.append(t, ys)}

def PDList.get_or_default(+xs: +List<PillarDeleg>, +idx: Nat) -> PillarDeleg:
  match xs idx:
    case Nil{} _:
      PillarDeleg{0n, 0n, 0n}
    case Con{h, _} 0n:
      h
    case Con{_, t} 1n+ip:
      PDList.get_or_default(t, ip)

def PDList.gather(+xs: +List<PillarDeleg>, +idxs: +List<Nat>) -> +List<PillarDeleg>:
  match idxs:
    case Nil{}:
      Nil{}
    case Con{i, t}:
      Con{PDList.get_or_default(xs, i), PDList.gather(xs, t)}

def PDList.has_name(+xs: +List<PillarDeleg>, +name: Nat) -> Bool:
  match xs:
    case Nil{}:
      False{}
    case Con{PillarDeleg{n, _, _}, t}:
      Bool.or(Nat.is_eq(n, name), PDList.has_name(t, name))

def PDList.unique_names(+xs: +List<PillarDeleg>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{PillarDeleg{n, _, _}, t}:
      Bool.and(Bool.not(PDList.has_name(t, n)), PDList.unique_names(t))

def PDList.disjoint(+xs: +List<PillarDeleg>, +ys: +List<PillarDeleg>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{PillarDeleg{n, _, _}, t}:
      Bool.and(Bool.not(PDList.has_name(ys, n)), PDList.disjoint(t, ys))

# Sorted ascending-key map of full PillarRec entries (active iff revoke_time == 0n).
def PillarMap.set_pick(+c: Cmp, +p: PillarRec, +ep: PillarRec, +t: +List<PillarRec>, +rec: +List<PillarRec>) -> +List<PillarRec>:
  match c:
    case LT{}:
      Con{p, Con{ep, t}}
    case EQ{}:
      Con{p, t}
    case GT{}:
      Con{ep, rec}

def PillarMap.set(+m: +List<PillarRec>, +p: PillarRec) -> +List<PillarRec>:
  match m p:
    case Nil{} PillarRec{n, prod, rev}:
      [PillarRec{n, prod, rev}]
    case Con{PillarRec{en, eprod, erev}, t} PillarRec{n, prod, rev}:
      PillarMap.set_pick(Nat.cmp(n, en), PillarRec{n, prod, rev}, PillarRec{en, eprod, erev}, t, PillarMap.set(t, PillarRec{n, prod, rev}))

def PillarMap.del_pick(+c: Cmp, +ep: PillarRec, +t: +List<PillarRec>, +rec: +List<PillarRec>) -> +List<PillarRec>:
  match c:
    case LT{}:
      Con{ep, t}
    case EQ{}:
      t
    case GT{}:
      Con{ep, rec}

def PillarMap.del(+m: +List<PillarRec>, +name: Nat) -> +List<PillarRec>:
  match m:
    case Nil{}:
      Nil{}
    case Con{PillarRec{en, eprod, erev}, t}:
      PillarMap.del_pick(Nat.cmp(name, en), PillarRec{en, eprod, erev}, t, PillarMap.del(t, name))

# Extract active pillars (revoke_time == 0n) as a sorted NatMap<name, producer>.
def PillarMap.active_entries(+m: +List<PillarRec>) -> +List<NatEntry>:
  match m:
    case Nil{}:
      Nil{}
    case Con{PillarRec{n, prod, rev}, t}:
      Bool.pick(+List<NatEntry>, Nat.is_eq(rev, 0n), Con{NatEntry{n, prod}, PillarMap.active_entries(t)}, PillarMap.active_entries(t))

# Full canonical chain state (brute-force oracle for ComputePillarDelegations).
type FullState is Data:
  FullState{
    pillars: +List<PillarRec>,
    delegs: +List<NatEntry>,
    znn: +List<NatEntry>
  }

def FullState.empty() -> FullState:
  FullState{Nil{}, Nil{}, Nil{}}

def FullState.znn_of(+fs: FullState) -> +List<NatEntry>:
  match fs:
    case FullState{_, _, zs}:
      zs

# Brute-force scan of pillar `p`'s delegated ZNN weight across all delegations.
def FullState.scan_weight(+ds: +List<NatEntry>, +zs: +List<NatEntry>, +p: Nat) -> Nat:
  match ds:
    case Nil{}:
      0n
    case Con{NatEntry{b, pname}, t}:
      +contrib = Bool.pick(Nat, Nat.is_eq(pname, p), NatMap.get_or_zero(zs, b), 0n)
      Nat.add(contrib, FullState.scan_weight(t, zs, p))

# Delegator-scoped ZNN map: restricts `zs` strictly to keys present in `ds`.
def FullState.scope_znn(+ds: +List<NatEntry>, +zs: +List<NatEntry>) -> +List<NatEntry>:
  match ds:
    case Nil{}:
      Nil{}
    case Con{NatEntry{b, _}, t}:
      Con{NatEntry{b, NatMap.get_or_zero(zs, b)}, FullState.scope_znn(t, zs)}

def FullState.build_delegs(+actives: +List<NatEntry>, +ds: +List<NatEntry>, +zs: +List<NatEntry>) -> +List<PillarDeleg>:
  match actives:
    case Nil{}:
      Nil{}
    case Con{NatEntry{name, prod}, t}:
      Con{PillarDeleg{name, prod, FullState.scan_weight(ds, zs, name)}, FullState.build_delegs(t, ds, zs)}

def FullState.compute_delegations(+fs: FullState) -> +List<PillarDeleg>:
  match fs:
    case FullState{ps, ds, zs}:
      SortPD.sort(FullState.build_delegs(PillarMap.active_entries(ps), ds, zs))

# Momentum patch deltas observed by both FullState and incremental DelegationIndex.
type MomDelta is Data:
  DPillarPut{name: Nat, producer: Nat, revoke_time: Nat}
  DPillarDel{name: Nat}
  DDelegPut{backer: Nat, pillar: Nat}
  DDelegDel{backer: Nat}
  DZnnSet{addr: Nat, bal: Nat}

type MomBatch is Data:
  MomBatch{height: Nat, deltas: +List<MomDelta>}

def MomList.len(+ms: +List<MomBatch>) -> Nat:
  match ms:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+MomList.len(t)

def FullState.apply_delta(+fs: FullState, +d: MomDelta) -> FullState:
  match fs d:
    case FullState{ps, ds, zs} DPillarPut{n, prod, rev}:
      FullState{PillarMap.set(ps, PillarRec{n, prod, rev}), ds, zs}
    case FullState{ps, ds, zs} DPillarDel{n}:
      FullState{PillarMap.del(ps, n), ds, zs}
    case FullState{ps, ds, zs} DDelegPut{b, p}:
      FullState{ps, NatMap.set(ds, b, p), zs}
    case FullState{ps, ds, zs} DDelegDel{b}:
      FullState{ps, NatMap.del(ds, b), zs}
    case FullState{ps, ds, zs} DZnnSet{a, bal}:
      FullState{ps, ds, NatMap.set(zs, a, bal)}

def FullState.apply_deltas(+ds: +List<MomDelta>, +fs: FullState) -> FullState:
  match ds:
    case Nil{}:
      fs
    case Con{d, t}:
      FullState.apply_deltas(t, FullState.apply_delta(fs, d))

def FullState.apply_moms(+ms: +List<MomBatch>, +fs: FullState) -> FullState:
  match ms:
    case Nil{}:
      fs
    case Con{MomBatch{_, ds}, rest}:
      FullState.apply_moms(rest, FullState.apply_deltas(ds, fs))

# Incremental DelegationIndex matching crates/zenon-chain/src/indexes/delegation_index.rs.
type UndoOp is Data:
  UndoActivePillar{name: Nat, prev: Maybe<&2, Nat>}
  UndoBacker{backer: Nat, prev_pillar: Maybe<&2, Nat>, prev_bal: Maybe<&2, Nat>}

type UndoFrame is Data:
  UndoFrame{height: Nat, prev_h: Nat, ops: +List<UndoOp>}

def UndoOps.rev_go(+xs: +List<UndoOp>, +acc: +List<UndoOp>) -> +List<UndoOp>:
  match xs:
    case Nil{}:
      acc
    case Con{h, t}:
      UndoOps.rev_go(t, Con{h, acc})

def UndoOps.rev(+xs: +List<UndoOp>) -> +List<UndoOp>:
  UndoOps.rev_go(xs, Nil{})

type DelegIdx is Data:
  DelegIdx{
    frontier_h: Nat,
    active_pillars: +List<NatEntry>,
    backer_to_pillar: +List<NatEntry>,
    scoped_znn: +List<NatEntry>,
    pillar_weights: +List<NatEntry>,
    undo: +List<UndoFrame>
  }

def DelegIdx.empty() -> DelegIdx:
  DelegIdx{0n, Nil{}, Nil{}, Nil{}, Nil{}, Nil{}}

def DelegIdx.fh_of(+idx: DelegIdx) -> Nat:
  match idx:
    case DelegIdx{fh, _, _, _, _, _}:
      fh

def DelegIdx.ap_of(+idx: DelegIdx) -> +List<NatEntry>:
  match idx:
    case DelegIdx{_, ap, _, _, _, _}:
      ap

def DelegIdx.bp_of(+idx: DelegIdx) -> +List<NatEntry>:
  match idx:
    case DelegIdx{_, _, bp, _, _, _}:
      bp

def DelegIdx.sz_of(+idx: DelegIdx) -> +List<NatEntry>:
  match idx:
    case DelegIdx{_, _, _, sz, _, _}:
      sz

def DelegIdx.ws_of(+idx: DelegIdx) -> +List<NatEntry>:
  match idx:
    case DelegIdx{_, _, _, _, ws, _}:
      ws

def DelegIdx.eq(+a: DelegIdx, +b: DelegIdx) -> Bool:
  match a b:
    case DelegIdx{fa, apa, bpa, sza, wsa, _} DelegIdx{fb, apb, bpb, szb, wsb, _}:
      Bool.and(Nat.is_eq(fa, fb),
        Bool.and(NatMap.eq(apa, apb),
          Bool.and(NatMap.eq(bpa, bpb),
            Bool.and(NatMap.eq(sza, szb), NatMap.eq(wsa, wsb)))))

def DelegIdx.opt_bal_for_pillar(+next_p: Maybe<&2, Nat>, +next_b: Maybe<&2, Nat>) -> Maybe<&2, Nat>:
  match next_p:
    case None{}:
      None{}
    case Some{_}:
      Some{NatMap.get_or_zero.go(next_b)}

def DelegIdx.adjust_weight(+ws: +List<NatEntry>, +p: Nat, +delta: Nat, +is_add: Bool) -> +List<NatEntry>:
  +cur = NatMap.get_or_zero(ws, p)
  +next = Bool.pick(Nat, is_add, Nat.add(cur, delta), Nat.sub(cur, delta))
  NatMap.set_nonzero(ws, p, next)

def DelegIdx.sub_old_backer(+ws: +List<NatEntry>, +prev_p: Maybe<&2, Nat>, +prev_b: Maybe<&2, Nat>) -> +List<NatEntry>:
  match prev_p:
    case None{}:
      ws
    case Some{old_p}:
      DelegIdx.adjust_weight(ws, old_p, NatMap.get_or_zero.go(prev_b), False{})

def DelegIdx.add_new_backer(+ws: +List<NatEntry>, +next_p: Maybe<&2, Nat>, +next_b: Maybe<&2, Nat>) -> +List<NatEntry>:
  match next_p:
    case None{}:
      ws
    case Some{new_p}:
      DelegIdx.adjust_weight(ws, new_p, NatMap.get_or_zero.go(next_b), True{})

def DelegIdx.set_backer(+idx: DelegIdx, +backer: Nat, +next_p: Maybe<&2, Nat>, +next_b: Maybe<&2, Nat>) -> DelegIdx:
  match idx:
    case DelegIdx{fh, ap, bp, sz, ws, undo}:
      +prev_p = NatMap.get(bp, backer)
      +prev_b = NatMap.get(sz, backer)
      +ws1 = DelegIdx.sub_old_backer(ws, prev_p, prev_b)
      +ws2 = DelegIdx.add_new_backer(ws1, next_p, next_b)
      +bp2 = NatMap.set_opt(bp, backer, next_p)
      +sz2 = NatMap.set_opt(sz, backer, DelegIdx.opt_bal_for_pillar(next_p, next_b))
      DelegIdx{fh, ap, bp2, sz2, ws2, undo}

def DelegIdx.lookup_bal_pick(+ov: Maybe<&2, Nat>, +fallback: Nat) -> Nat:
  match ov:
    case Some{v}:
      v
    case None{}:
      fallback

def DelegIdx.lookup_bal_after_patch(+scoped_znn: +List<NatEntry>, +base_znn: +List<NatEntry>, +addr: Nat) -> Nat:
  DelegIdx.lookup_bal_pick(NatMap.get(scoped_znn, addr), NatMap.get_or_zero(base_znn, addr))

def DelegIdx.lookup_bal(+patch_znn: +List<NatEntry>, +scoped_znn: +List<NatEntry>, +base_znn: +List<NatEntry>, +addr: Nat) -> Nat:
  DelegIdx.lookup_bal_pick(NatMap.get(patch_znn, addr), DelegIdx.lookup_bal_after_patch(scoped_znn, base_znn, addr))

type MomStep is Data:
  MomStep{idx: DelegIdx, patch_znn: +List<NatEntry>, ops: +List<UndoOp>}

def DelegIdx.apply_znn_set_go(+bp_entry: Maybe<&2, Nat>, +idx: DelegIdx, +pz1: +List<NatEntry>, +ops: +List<UndoOp>, +addr: Nat, +bal: Nat) -> MomStep:
  match bp_entry idx:
    case None{} DelegIdx{fh, ap, bp, sz, ws, undo}:
      MomStep{DelegIdx{fh, ap, bp, sz, ws, undo}, pz1, ops}
    case Some{p} DelegIdx{fh, ap, bp, sz, ws, undo}:
      +prev_b = NatMap.get(sz, addr)
      +idx1 = DelegIdx.set_backer(DelegIdx{fh, ap, bp, sz, ws, undo}, addr, Some{p}, Some{bal})
      MomStep{idx1, pz1, Con{UndoBacker{addr, Some{p}, prev_b}, ops}}

def DelegIdx.apply_znn_set(+idx: DelegIdx, +pz1: +List<NatEntry>, +ops: +List<UndoOp>, +addr: Nat, +bal: Nat) -> MomStep:
  DelegIdx.apply_znn_set_go(NatMap.get(DelegIdx.bp_of(idx), addr), idx, pz1, ops, addr, bal)

def DelegIdx.apply_delta_mom(+st: MomStep, +base_znn: +List<NatEntry>, +d: MomDelta) -> MomStep:
  match st d:
    case MomStep{DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} DPillarPut{n, prod, rev}:
      +prev = NatMap.get(ap, n)
      +next_ap = Bool.pick(+List<NatEntry>, Nat.is_eq(rev, 0n), NatMap.set(ap, n, prod), NatMap.del(ap, n))
      MomStep{DelegIdx{fh, next_ap, bp, sz, ws, undo}, pz, Con{UndoActivePillar{n, prev}, ops}}
    case MomStep{DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} DPillarDel{n}:
      +prev = NatMap.get(ap, n)
      MomStep{DelegIdx{fh, NatMap.del(ap, n), bp, sz, ws, undo}, pz, Con{UndoActivePillar{n, prev}, ops}}
    case MomStep{DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} DDelegPut{b, p}:
      +prev_p = NatMap.get(bp, b)
      +prev_b = NatMap.get(sz, b)
      +bal = DelegIdx.lookup_bal(pz, sz, base_znn, b)
      +idx1 = DelegIdx.set_backer(DelegIdx{fh, ap, bp, sz, ws, undo}, b, Some{p}, Some{bal})
      MomStep{idx1, pz, Con{UndoBacker{b, prev_p, prev_b}, ops}}
    case MomStep{DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} DDelegDel{b}:
      +prev_p = NatMap.get(bp, b)
      +prev_b = NatMap.get(sz, b)
      +idx1 = DelegIdx.set_backer(DelegIdx{fh, ap, bp, sz, ws, undo}, b, None{}, None{})
      MomStep{idx1, pz, Con{UndoBacker{b, prev_p, prev_b}, ops}}
    case MomStep{idx, pz, ops} DZnnSet{addr, bal}:
      DelegIdx.apply_znn_set(idx, NatMap.set(pz, addr, bal), ops, addr, bal)

def DelegIdx.apply_deltas_mom(+ds: +List<MomDelta>, +st: MomStep, +base_znn: +List<NatEntry>) -> MomStep:
  match ds:
    case Nil{}:
      st
    case Con{d, t}:
      DelegIdx.apply_deltas_mom(t, DelegIdx.apply_delta_mom(st, base_znn, d), base_znn)

def DelegIdx.finish_mom(+prev_h: Nat, +h: Nat, +st: MomStep) -> DelegIdx:
  match st:
    case MomStep{DelegIdx{_, ap, bp, sz, ws, undo}, _, ops}:
      DelegIdx{h, ap, bp, sz, ws, Con{UndoFrame{h, prev_h, ops}, undo}}

def DelegIdx.apply_mom(+idx: DelegIdx, +base_znn: +List<NatEntry>, +h: Nat, +ds: +List<MomDelta>) -> DelegIdx:
  +prev_h = DelegIdx.fh_of(idx)
  DelegIdx.finish_mom(prev_h, h, DelegIdx.apply_deltas_mom(ds, MomStep{idx, Nil{}, Nil{}}, base_znn))

def DelegIdx.apply_moms(+ms: +List<MomBatch>, +idx: DelegIdx, +fs: FullState) -> DelegIdx:
  match ms:
    case Nil{}:
      idx
    case Con{MomBatch{h, ds}, rest}:
      +idx1 = DelegIdx.apply_mom(idx, FullState.znn_of(fs), h, ds)
      +fs1 = FullState.apply_deltas(ds, fs)
      DelegIdx.apply_moms(rest, idx1, fs1)

def DelegIdx.apply_undo_op(+idx: DelegIdx, +op: UndoOp) -> DelegIdx:
  match idx op:
    case DelegIdx{fh, ap, bp, sz, ws, undo} UndoActivePillar{n, prev}:
      DelegIdx{fh, NatMap.set_opt(ap, n, prev), bp, sz, ws, undo}
    case idx UndoBacker{b, prev_p, prev_b}:
      DelegIdx.set_backer(idx, b, prev_p, prev_b)

def DelegIdx.apply_undo_ops(+ops: +List<UndoOp>, +idx: DelegIdx) -> DelegIdx:
  match ops:
    case Nil{}:
      idx
    case Con{op, rest}:
      DelegIdx.apply_undo_ops(rest, DelegIdx.apply_undo_op(idx, op))

def DelegIdx.unwind_one(+idx: DelegIdx) -> DelegIdx:
  match idx:
    case DelegIdx{fh, ap, bp, sz, ws, Nil{}}:
      DelegIdx{fh, ap, bp, sz, ws, Nil{}}
    case DelegIdx{_, ap, bp, sz, ws, Con{UndoFrame{_, prev_h, ops}, rest}}:
      DelegIdx.apply_undo_ops(ops, DelegIdx{prev_h, ap, bp, sz, ws, rest})

def DelegIdx.unwind_n(+n: Nat, +idx: DelegIdx) -> DelegIdx:
  match n:
    case 0n:
      idx
    case 1n+np:
      DelegIdx.unwind_n(np, DelegIdx.unwind_one(idx))

def DelegIdx.build_delegs(+actives: +List<NatEntry>, +ws: +List<NatEntry>) -> +List<PillarDeleg>:
  match actives:
    case Nil{}:
      Nil{}
    case Con{NatEntry{name, prod}, t}:
      Con{PillarDeleg{name, prod, NatMap.get_or_zero(ws, name)}, DelegIdx.build_delegs(t, ws)}

def DelegIdx.compute_delegations(+idx: DelegIdx) -> +List<PillarDeleg>:
  match idx:
    case DelegIdx{_, ap, _, _, ws, _}:
      SortPD.sort(DelegIdx.build_delegs(ap, ws))

def DelegIdx.check_synced_at(+idx: DelegIdx, +fs: FullState, +p: Nat) -> Bool:
  match idx fs:
    case DelegIdx{_, ap, bp, sz, ws, _} FullState{ps, ds, zs}:
      Bool.and(NatMap.eq(ap, PillarMap.active_entries(ps)),
        Bool.and(NatMap.eq(bp, ds),
          Bool.and(NatMap.eq(sz, FullState.scope_znn(ds, zs)),
            Nat.is_eq(NatMap.get_or_zero(ws, p), FullState.scan_weight(ds, zs, p)))))

# =============================================================================
# 2. ElectionAlgorithm & GoRandV1 (Perm i=0 tap, filterByWeight, filterRandom)
# =============================================================================

type Rng is Data:
  Rng{state: Nat, draws: Nat}

type RngDraw is Data:
  RngDraw{val: Nat, rng: Rng}

type PermOut is Data:
  PermOut{idxs: +List<Nat>, rng: Rng}

def Rng.draws_of(+r: Rng) -> Nat:
  match r:
    case Rng{_, d}:
      d

def RngDraw.val_of(+d: RngDraw) -> Nat:
  match d:
    case RngDraw{v, _}:
      v

def RngDraw.rng_of(+d: RngDraw) -> Rng:
  match d:
    case RngDraw{_, r}:
      r

def PermOut.idxs_of(+p: PermOut) -> +List<Nat>:
  match p:
    case PermOut{idxs, _}:
      idxs

def PermOut.rng_of(+p: PermOut) -> Rng:
  match p:
    case PermOut{_, r}:
      r

def Rng.init(+seed: Nat) -> Rng:
  Rng{Nat.mod(seed, 61n), 0n}

def Rng.intn(+r: Rng, +bound: Nat) -> RngDraw:
  match r:
    case Rng{st, draws}:
      +next_st = Nat.mod(Nat.add(Nat.mul(st, 5n), 3n), 61n)
      +v = Nat.mod(next_st, bound)
      RngDraw{v, Rng{next_st, 1n+draws}}

# Inside-out Fisher-Yates step matching Go math/rand Perm(n):
#   m[i] = m[j]; m[j] = i   (for 0 <= j <= i).
def Rng.perm_step(+arr: +List<Nat>, +i: Nat, +j: Nat) -> +List<Nat>:
  Bool.pick(+List<Nat>, Nat.is_eq(j, i),
    NatList.snoc(arr, i),
    NatList.snoc(NatList.set(arr, j, i), NatList.get_or_zero(arr, j)))

def Rng.perm_go(+rem: Nat, +r: Rng, +i: Nat, +arr: +List<Nat>) -> PermOut:
  match rem:
    case 0n:
      PermOut{arr, r}
    case 1n+rp:
      +draw = Rng.intn(r, 1n+i)
      Rng.perm_go(rp, RngDraw.rng_of(draw), 1n+i, Rng.perm_step(arr, i, RngDraw.val_of(draw)))

# GoRandV1.Perm(n): MUST consume 1 PRNG draw at i = 0 (Intn(1)), total n draws.
def Rng.perm(+r: Rng, +n: Nat) -> PermOut:
  match n:
    case 0n:
      PermOut{Nil{}, r}
    case 1n+np:
      Rng.perm_go(1n+np, r, 0n, Nil{})

type SplitPD is Data:
  SplitPD{group_a: +List<PillarDeleg>, group_b: +List<PillarDeleg>}

def SplitPD.ga_of(+s: SplitPD) -> +List<PillarDeleg>:
  match s:
    case SplitPD{ga, _}:
      ga

def SplitPD.gb_of(+s: SplitPD) -> +List<PillarDeleg>:
  match s:
    case SplitPD{_, gb}:
      gb

type ElectionOut is Data:
  ElectOk{producers: +List<PillarDeleg>, rng_draws: Nat}
  ErrNoActivePillars{}

def Election.split_sorted(+sorted: +List<PillarDeleg>, +node_count: Nat) -> SplitPD:
  SplitPD{PDList.take(sorted, node_count), PDList.drop(sorted, node_count)}

# Go consensus/election_algorithm.go:88-100.
def Election.filter_by_weight(+delegs: +List<PillarDeleg>, +node_count: Nat) -> SplitPD:
  Bool.pick(SplitPD, Nat.is_le(SortPD.len(delegs), node_count),
    SplitPD{delegs, Nil{}},
    Election.split_sorted(SortPD.sort(delegs), node_count))

type SelOut is Data:
  SelOut{selected: +List<PillarDeleg>, draws: Nat}

def SelOut.sel_of(+s: SelOut) -> +List<PillarDeleg>:
  match s:
    case SelOut{sel, _}:
      sel

def SelOut.draws_of(+s: SelOut) -> Nat:
  match s:
    case SelOut{_, d}:
      d

type SmallState is Data:
  SmallState{acc: +List<PillarDeleg>, rng: Rng, draws: Nat}

def SmallState.acc_of(+s: SmallState) -> +List<PillarDeleg>:
  match s:
    case SmallState{acc, _, _}:
      acc

def SmallState.rng_of(+s: SmallState) -> Rng:
  match s:
    case SmallState{_, r, _}:
      r

def SmallState.draws_of(+s: SmallState) -> Nat:
  match s:
    case SmallState{_, _, d}:
      d

def Election.repeat_block(+n: Nat, +blk: +List<PillarDeleg>) -> +List<PillarDeleg>:
  match n:
    case 0n:
      Nil{}
    case 1n+np:
      PDList.append(blk, Election.repeat_block(np, blk))

# Go consensus/election_algorithm.go:112-118: re-seed PRNG from `seed` on every
# small-group fill round so every fill round repeats identically.
def Election.small_step(+need: Bool, +ga: +List<PillarDeleg>, +seed: Nat, +st: SmallState) -> SmallState:
  match need st:
    case False{} SmallState{acc, r, d}:
      SmallState{acc, r, d}
    case True{} SmallState{acc, r, d}:
      +po = Rng.perm(Rng.init(seed), SortPD.len(ga))
      SmallState{PDList.append(acc, PDList.gather(ga, PermOut.idxs_of(po))), PermOut.rng_of(po), Nat.add(d, Rng.draws_of(PermOut.rng_of(po)))}

def Election.filter_random_small_go(+fuel: Nat, +ga: +List<PillarDeleg>, +total: Nat, +seed: Nat, +st: SmallState) -> SmallState:
  match fuel:
    case 0n:
      st
    case 1n+fp:
      +need = Nat.is_lt(SortPD.len(SmallState.acc_of(st)), total)
      Election.filter_random_small_go(fp, ga, total, seed, Election.small_step(need, ga, seed, st))

def Election.filter_random_small(+ga: +List<PillarDeleg>, +total: Nat, +seed: Nat) -> SelOut:
  +st = Election.filter_random_small_go(total, ga, total, seed, SmallState{Nil{}, Rng.init(seed), 0n})
  SelOut{PDList.take(SmallState.acc_of(st), total), SmallState.draws_of(st)}

def Election.filter_random_full(+ga: +List<PillarDeleg>, +gb: +List<PillarDeleg>, +total: Nat, +rand_count: Nat, +seed: Nat) -> SelOut:
  +top_total = Nat.sub(total, rand_count)
  +po1 = Rng.perm(Rng.init(seed), total)
  +top_idxs = PermOut.idxs_of(po1)
  +top_sel = PDList.gather(ga, NatList.take(top_idxs, top_total))
  +ga_unselected = PDList.gather(ga, NatList.drop(top_idxs, top_total))
  +gb_ext = PDList.append(gb, ga_unselected)
  +po2 = Rng.perm(Rng.init(1n+seed), SortPD.len(gb_ext))
  +rand_sel = PDList.gather(gb_ext, NatList.take(PermOut.idxs_of(po2), rand_count))
  SelOut{PDList.append(top_sel, rand_sel), Nat.add(Rng.draws_of(PermOut.rng_of(po1)), Rng.draws_of(PermOut.rng_of(po2)))}

# Go consensus/election_algorithm.go:102-120: sort both groupA and groupB before
# selecting producers (including small groups len(groupA) < total).
def Election.filter_random(+ga: +List<PillarDeleg>, +gb: +List<PillarDeleg>, +total: Nat, +rand_count: Nat, +seed: Nat) -> SelOut:
  +ga_sorted = SortPD.sort(ga)
  +gb_sorted = SortPD.sort(gb)
  Bool.pick(SelOut, Nat.is_lt(SortPD.len(ga_sorted), total),
    Election.filter_random_small(ga_sorted, total, seed),
    Election.filter_random_full(ga_sorted, gb_sorted, total, rand_count, seed))

def Election.shuffle_order(+selected: +List<PillarDeleg>, +prior_draws: Nat, +seed: Nat) -> ElectionOut:
  +po3 = Rng.perm(Rng.init(seed), SortPD.len(selected))
  ElectOk{PDList.gather(selected, PermOut.idxs_of(po3)), Nat.add(prior_draws, Rng.draws_of(PermOut.rng_of(po3)))}

def Election.select_producers(+delegs: +List<PillarDeleg>, +node_count: Nat, +rand_count: Nat, +seed: Nat) -> ElectionOut:
  match delegs:
    case Nil{}:
      ErrNoActivePillars{}
    case Con{h, t}:
      +sp = Election.filter_by_weight(Con{h, t}, node_count)
      +so = Election.filter_random(SplitPD.ga_of(sp), SplitPD.gb_of(sp), node_count, rand_count, seed)
      Election.shuffle_order(SelOut.sel_of(so), SelOut.draws_of(so), seed)

def Election.result_len(+out: ElectionOut) -> Maybe<&2, Nat>:
  match out:
    case ErrNoActivePillars{}:
      None{}
    case ElectOk{prods, _}:
      Some{SortPD.len(prods)}

def Election.result_unique_names(+out: ElectionOut) -> Bool:
  match out:
    case ErrNoActivePillars{}:
      False{}
    case ElectOk{prods, _}:
      PDList.unique_names(prods)

def ElectionOut.eq(+a: ElectionOut, +b: ElectionOut) -> Bool:
  match a b:
    case ErrNoActivePillars{} ErrNoActivePillars{}:
      True{}
    case ElectOk{pa, da} ElectOk{pb, db}:
      Bool.and(SortPD.eq(pa, pb), Nat.is_eq(da, db))
    case _ _:
      False{}

# =============================================================================
# 3. Points, EndHash Continuity (B11 #6), Reorg Invalidation & 0-Loop EpochCache
# =============================================================================

type Point is Data:
  Point{prev_hash: Nat, end_hash: Nat, total_weight: Nat, expected: Nat, factual: Nat}

def Point.prev_hash_of(+pt: Point) -> Nat:
  match pt:
    case Point{ph, _, _, _, _}:
      ph

def Point.end_hash_of(+pt: Point) -> Nat:
  match pt:
    case Point{_, eh, _, _, _}:
      eh

def Point.total_weight_of(+pt: Point) -> Nat:
  match pt:
    case Point{_, _, tw, _, _}:
      tw

def Point.expected_of(+pt: Point) -> Nat:
  match pt:
    case Point{_, _, _, ex, _}:
      ex

def Point.factual_of(+pt: Point) -> Nat:
  match pt:
    case Point{_, _, _, _, fa}:
      fa

def Point.eq(+a: Point, +b: Point) -> Bool:
  match a b:
    case Point{pa, ea, wa, xa, fa} Point{pb, eb, wb, xb, fb}:
      Bool.and(Nat.is_eq(pa, pb),
        Bool.and(Nat.is_eq(ea, eb),
          Bool.and(Nat.is_eq(wa, wb),
            Bool.and(Nat.is_eq(xa, xb), Nat.is_eq(fa, fb)))))

def MaybePoint.eq(+a: Maybe<&2, Point>, +b: Maybe<&2, Point>) -> Bool:
  match a b:
    case None{} None{}:
      True{}
    case Some{pa} Some{pb}:
      Point.eq(pa, pb)
    case _ _:
      False{}

type PointOut is Data:
  PointOk{pt: Point}
  ErrEndHashMismatch{}

def PointOut.eq(+a: PointOut, +b: PointOut) -> Bool:
  match a b:
    case ErrEndHashMismatch{} ErrEndHashMismatch{}:
      True{}
    case PointOk{pa} PointOk{pb}:
      Point.eq(pa, pb)
    case _ _:
      False{}

def Point.mk_ok(+pt: Point) -> PointOut:
  PointOk{pt}

# Go consensus/storage/point.go:130-148: LeftAppend strictly requires
# left.EndHash == right.PrevHash (B11 #6).
def Point.left_append(+right: Point, +left: Point) -> PointOut:
  match right left:
    case Point{r_prev, r_end, r_w, r_exp, r_fac} Point{l_prev, l_end, l_w, l_exp, l_fac}:
      +merged = Point.mk_ok(Point{l_prev, r_end, Nat.add(r_w, l_w), Nat.add(r_exp, l_exp), Nat.add(r_fac, l_fac)})
      Bool.pick(PointOut, Nat.is_eq(l_end, r_prev), merged, ErrEndHashMismatch{})

type PointEntry is Data:
  PointEntry{tick: Nat, pt: Point}

def PointMap.get_pick(+c: Cmp, +v: Point, +rest: Maybe<&2, Point>) -> Maybe<&2, Point>:
  match c:
    case LT{}:
      None{}
    case EQ{}:
      Some{v}
    case GT{}:
      rest

def PointMap.get(+m: +List<PointEntry>, +k: Nat) -> Maybe<&2, Point>:
  match m:
    case Nil{}:
      None{}
    case Con{PointEntry{ek, ev}, t}:
      PointMap.get_pick(Nat.cmp(k, ek), ev, PointMap.get(t, k))

def PointMap.set_pick(+c: Cmp, +k: Nat, +v: Point, +ek: Nat, +ev: Point, +t: +List<PointEntry>, +rec: +List<PointEntry>) -> +List<PointEntry>:
  match c:
    case LT{}:
      Con{PointEntry{k, v}, Con{PointEntry{ek, ev}, t}}
    case EQ{}:
      Con{PointEntry{ek, v}, t}
    case GT{}:
      Con{PointEntry{ek, ev}, rec}

def PointMap.set(+m: +List<PointEntry>, +k: Nat, +v: Point) -> +List<PointEntry>:
  match m:
    case Nil{}:
      [PointEntry{k, v}]
    case Con{PointEntry{ek, ev}, t}:
      PointMap.set_pick(Nat.cmp(k, ek), k, v, ek, ev, t, PointMap.set(t, k, v))

def PointMap.delete_range(+m: +List<PointEntry>, +lo: Nat, +hi: Nat) -> +List<PointEntry>:
  match m:
    case Nil{}:
      Nil{}
    case Con{PointEntry{ek, ev}, t}:
      Bool.pick(+List<PointEntry>, Bool.and(Nat.is_le(lo, ek), Nat.is_le(ek, hi)),
        PointMap.delete_range(t, lo, hi),
        Con{PointEntry{ek, ev}, PointMap.delete_range(t, lo, hi)})

def PointMap.keys_gt(+m: +List<PointEntry>, +lo: Nat) -> Bool:
  match m:
    case Nil{}:
      True{}
    case Con{PointEntry{ek, _}, t}:
      Bool.and(Nat.is_gt(ek, lo), PointMap.keys_gt(t, ek))

def PointMap.sorted(+m: +List<PointEntry>) -> Bool:
  match m:
    case Nil{}:
      True{}
    case Con{PointEntry{ek, _}, t}:
      PointMap.keys_gt(t, ek)

def PointMap.eq(+a: +List<PointEntry>, +b: +List<PointEntry>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{PointEntry{ka, va}, ta} Con{PointEntry{kb, vb}, tb}:
      Bool.and(Nat.is_eq(ka, kb), Bool.and(Point.eq(va, vb), PointMap.eq(ta, tb)))
    case _ _:
      False{}

type ResolveOut is Data:
  ResolveOut{pt: Point, cache: +List<PointEntry>, hit: Bool}

def ResolveOut.pt_of(+r: ResolveOut) -> Point:
  match r:
    case ResolveOut{pt, _, _}:
      pt

def ResolveOut.cache_of(+r: ResolveOut) -> +List<PointEntry>:
  match r:
    case ResolveOut{_, c, _}:
      c

def ResolveOut.hit_of(+r: ResolveOut) -> Bool:
  match r:
    case ResolveOut{_, _, h}:
      h

def PointsCache.resolve_finished_hit(+cache: +List<PointEntry>, +tick: Nat, +cached: Point, +canon_end_hash: Nat, +fresh: Point) -> ResolveOut:
  Bool.pick(ResolveOut, Nat.is_eq(Point.end_hash_of(cached), canon_end_hash),
    ResolveOut{cached, cache, True{}},
    ResolveOut{fresh, PointMap.set(cache, tick, fresh), False{}})

def PointsCache.resolve_finished(+found: Maybe<&2, Point>, +cache: +List<PointEntry>, +tick: Nat, +canon_end_hash: Nat, +fresh: Point) -> ResolveOut:
  match found:
    case None{}:
      ResolveOut{fresh, PointMap.set(cache, tick, fresh), False{}}
    case Some{cached}:
      PointsCache.resolve_finished_hit(cache, tick, cached, canon_end_hash, fresh)

# Go consensus/points.go:192-217, 320-353: finished tick checks cached.EndHash == canon_end_hash;
# unfinished tick neither serves nor mutates finished cache.
def PointsCache.resolve(+cache: +List<PointEntry>, +tick: Nat, +is_finished: Bool, +canon_end_hash: Nat, +fresh: Point) -> ResolveOut:
  match is_finished:
    case False{}:
      ResolveOut{fresh, cache, False{}}
    case True{}:
      PointsCache.resolve_finished(PointMap.get(cache, tick), cache, tick, canon_end_hash, fresh)

# Cursor encoding Go/Rust i64 last_completed_{period,epoch}:
# None{} represents -1 (no tick completed yet); Some{k} represents k >= 0.
def Cursor.pred_of(+t: Nat) -> Maybe<&2, Nat>:
  match t:
    case 0n:
      None{}
    case 1n+tp:
      Some{tp}

def Cursor.min(+a: Maybe<&2, Nat>, +b: Maybe<&2, Nat>) -> Maybe<&2, Nat>:
  match a b:
    case None{} _:
      None{}
    case _ None{}:
      None{}
    case Some{x} Some{y}:
      Some{NatUtil.min(x, y)}

def Cursor.le(+a: Maybe<&2, Nat>, +b: Maybe<&2, Nat>) -> Bool:
  match a b:
    case None{} _:
      True{}
    case Some{_} None{}:
      False{}
    case Some{x} Some{y}:
      Nat.is_le(x, y)

def Cursor.strictly_lt(+c: Maybe<&2, Nat>, +bound: Nat) -> Bool:
  match c:
    case None{}:
      True{}
    case Some{k}:
      Nat.is_lt(k, bound)

def Cursor.max_nat(+c: Maybe<&2, Nat>, +x: Nat) -> Nat:
  match c:
    case None{}:
      x
    case Some{k}:
      NatUtil.max(k, x)

type PointsState is Data:
  PointsState{
    periods: +List<PointEntry>,
    epochs: +List<PointEntry>,
    last_period: Maybe<&2, Nat>,
    last_epoch: Maybe<&2, Nat>
  }

def PointsState.periods_of(+ps: PointsState) -> +List<PointEntry>:
  match ps:
    case PointsState{p, _, _, _}:
      p

def PointsState.epochs_of(+ps: PointsState) -> +List<PointEntry>:
  match ps:
    case PointsState{_, e, _, _}:
      e

def PointsState.last_period_of(+ps: PointsState) -> Maybe<&2, Nat>:
  match ps:
    case PointsState{_, _, lp, _}:
      lp

def PointsState.last_epoch_of(+ps: PointsState) -> Maybe<&2, Nat>:
  match ps:
    case PointsState{_, _, _, le}:
      le

def PointsState.target_tick(+del_tick: Nat, +frontier_tick: Maybe<&2, Nat>) -> Nat:
  match frontier_tick:
    case None{}:
      del_tick
    case Some{ft}:
      NatUtil.min(ft, del_tick)

# Production PointsImpl::delete_momentum (crates/zenon-consensus/src/points.rs, `rewind`):
# Go consensus/points.go DeleteMomentum is a no-op; v2 intentionally rewinds
# last_completed_period/last_completed_epoch via fetch_min(target - 1) and
# deletes existing stored keys in [target..=max(prev, deleted)] (RS-26) while
# preserving strict B11 #6 EndHash validation on every read.
def PointsState.delete_momentum(+ps: PointsState, +del_tick: Nat, +frontier_tick: Maybe<&2, Nat>, +mult: Nat) -> PointsState:
  match ps:
    case PointsState{periods, epochs, prev_p, prev_e}:
      +t_tick = PointsState.target_tick(del_tick, frontier_tick)
      +t_epoch = Nat.div(t_tick, mult)
      +del_epoch = Nat.div(del_tick, mult)
      +new_p = Cursor.min(prev_p, Cursor.pred_of(t_tick))
      +new_e = Cursor.min(prev_e, Cursor.pred_of(t_epoch))
      +p_hi = Cursor.max_nat(prev_p, del_tick)
      +e_hi = Cursor.max_nat(prev_e, del_epoch)
      PointsState{
        PointMap.delete_range(periods, t_tick, p_hi),
        PointMap.delete_range(epochs, t_epoch, e_hi),
        new_p,
        new_e
      }

# 0-loop epoch delegation cache matching ElectionManager::epoch_proof_cache
# (crates/zenon-consensus/src/election.rs, `epoch_delegations_at` and `delete_momentum`):
# maps epoch -> (proof_hash, averaged_delegations), gated on is_finalized &
# is_canonical on write, verified by proof_hash on read, cleared on rollback.
type EpochVal is Data:
  EpochVal{proof_hash: Nat, delegs: +List<PillarDeleg>}

type EpochEntry is Data:
  EpochEntry{epoch: Nat, val: EpochVal}

def EpochMap.get_pick(+c: Cmp, +v: EpochVal, +rest: Maybe<&2, EpochVal>) -> Maybe<&2, EpochVal>:
  match c:
    case LT{}:
      None{}
    case EQ{}:
      Some{v}
    case GT{}:
      rest

def EpochMap.get(+m: +List<EpochEntry>, +k: Nat) -> Maybe<&2, EpochVal>:
  match m:
    case Nil{}:
      None{}
    case Con{EpochEntry{ek, ev}, t}:
      EpochMap.get_pick(Nat.cmp(k, ek), ev, EpochMap.get(t, k))

def EpochMap.set_pick(+c: Cmp, +k: Nat, +v: EpochVal, +ek: Nat, +ev: EpochVal, +t: +List<EpochEntry>, +rec: +List<EpochEntry>) -> +List<EpochEntry>:
  match c:
    case LT{}:
      Con{EpochEntry{k, v}, Con{EpochEntry{ek, ev}, t}}
    case EQ{}:
      Con{EpochEntry{ek, v}, t}
    case GT{}:
      Con{EpochEntry{ek, ev}, rec}

def EpochMap.set(+m: +List<EpochEntry>, +k: Nat, +proof_hash: Nat, +delegs: +List<PillarDeleg>) -> +List<EpochEntry>:
  match m:
    case Nil{}:
      [EpochEntry{k, EpochVal{proof_hash, delegs}}]
    case Con{EpochEntry{ek, ev}, t}:
      EpochMap.set_pick(Nat.cmp(k, ek), k, EpochVal{proof_hash, delegs}, ek, ev, t, EpochMap.set(t, k, proof_hash, delegs))

def EpochMap.is_none(+m: Maybe<&2, EpochVal>) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{_}:
      False{}

type EpochCache is Data:
  EpochCache{entries: +List<EpochEntry>}

type EpochLookupOut is Data:
  EpochLookupOut{delegs: +List<PillarDeleg>, cache: EpochCache, hit: Bool}

def EpochLookupOut.delegs_of(+o: EpochLookupOut) -> +List<PillarDeleg>:
  match o:
    case EpochLookupOut{ds, _, _}:
      ds

def EpochLookupOut.cache_of(+o: EpochLookupOut) -> EpochCache:
  match o:
    case EpochLookupOut{_, c, _}:
      c

def EpochLookupOut.hit_of(+o: EpochLookupOut) -> Bool:
  match o:
    case EpochLookupOut{_, _, h}:
      h

def EpochCache.empty() -> EpochCache:
  EpochCache{Nil{}}

def EpochCache.entries_of(+ec: EpochCache) -> +List<EpochEntry>:
  match ec:
    case EpochCache{es}:
      es

def EpochCache.on_delete_momentum(+ec: EpochCache) -> EpochCache:
  EpochCache{Nil{}}

def EpochCache.lookup_verified(+found: Maybe<&2, EpochVal>, +proof_hash: Nat) -> Maybe<&2, +List<PillarDeleg>>:
  match found:
    case None{}:
      None{}
    case Some{EpochVal{stored_hash, delegs}}:
      Bool.pick(Maybe<&2, +List<PillarDeleg>>, Nat.is_eq(stored_hash, proof_hash),
        Some{delegs},
        None{})

def EpochCache.store_if_canonical(+ec: EpochCache, +epoch: Nat, +proof_hash: Nat, +is_finalized: Bool, +is_canonical: Bool, +delegs: +List<PillarDeleg>) -> EpochCache:
  match ec:
    case EpochCache{entries}:
      Bool.pick(EpochCache, Bool.and(is_finalized, is_canonical),
        EpochCache{EpochMap.set(entries, epoch, proof_hash, delegs)},
        EpochCache{entries})

def EpochCache.add_pd(+acc: +List<PillarDeleg>, +p: PillarDeleg) -> +List<PillarDeleg>:
  match acc p:
    case Nil{} PillarDeleg{n, prod, w}:
      [PillarDeleg{n, prod, w}]
    case Con{PillarDeleg{en, eprod, ew}, t} PillarDeleg{n, prod, w}:
      Bool.pick(+List<PillarDeleg>, Nat.is_eq(n, en),
        Con{PillarDeleg{en, eprod, Nat.add(ew, w)}, t},
        Con{PillarDeleg{en, eprod, ew}, EpochCache.add_pd(t, PillarDeleg{n, prod, w})})

def EpochCache.merge_tick(+tick: +List<PillarDeleg>, +acc: +List<PillarDeleg>) -> +List<PillarDeleg>:
  match tick:
    case Nil{}:
      acc
    case Con{p, t}:
      EpochCache.merge_tick(t, EpochCache.add_pd(acc, p))

def EpochCache.merge_ticks(+ticks: +List<+List<PillarDeleg>>, +acc: +List<PillarDeleg>) -> +List<PillarDeleg>:
  match ticks:
    case Nil{}:
      acc
    case Con{tk, rest}:
      EpochCache.merge_ticks(rest, EpochCache.merge_tick(tk, acc))

def EpochCache.ticks_len(+ticks: +List<+List<PillarDeleg>>) -> Nat:
  match ticks:
    case Nil{}:
      0n
    case Con{_, rest}:
      1n+EpochCache.ticks_len(rest)

def EpochCache.scale_delegs(+ds: +List<PillarDeleg>, +count: Nat) -> +List<PillarDeleg>:
  match ds:
    case Nil{}:
      Nil{}
    case Con{PillarDeleg{n, prod, w}, t}:
      Con{PillarDeleg{n, prod, Nat.div(w, count)}, EpochCache.scale_delegs(t, count)}

def EpochCache.compute_epoch_avg_go(+n: Nat, +ticks: +List<+List<PillarDeleg>>) -> +List<PillarDeleg>:
  match n:
    case 0n:
      Nil{}
    case 1n+np:
      SortPD.sort(EpochCache.scale_delegs(EpochCache.merge_ticks(ticks, Nil{}), 1n+np))

# Go consensus/api.go:101-130: average pillar weights across all ticks in epoch,
# integer division by tick count, sorted by SortPDByWeight.
def EpochCache.compute_epoch_avg(+ticks: +List<+List<PillarDeleg>>) -> +List<PillarDeleg>:
  EpochCache.compute_epoch_avg_go(EpochCache.ticks_len(ticks), ticks)

def EpochCache.get_or_compute_go(+hit_val: Maybe<&2, +List<PillarDeleg>>, +ec: EpochCache, +epoch: Nat, +proof_hash: Nat, +is_finalized: Bool, +is_canonical: Bool, +ticks: +List<+List<PillarDeleg>>) -> EpochLookupOut:
  match hit_val:
    case Some{cached}:
      EpochLookupOut{cached, ec, True{}}
    case None{}:
      +val = EpochCache.compute_epoch_avg(ticks)
      +ec1 = EpochCache.store_if_canonical(ec, epoch, proof_hash, is_finalized, is_canonical, val)
      EpochLookupOut{val, ec1, False{}}

def EpochCache.get_or_compute(+ec: EpochCache, +epoch: Nat, +proof_hash: Nat, +is_finalized: Bool, +is_canonical: Bool, +ticks: +List<+List<PillarDeleg>>) -> EpochLookupOut:
  +hit_val = Bool.pick(Maybe<&2, +List<PillarDeleg>>, is_finalized,
    EpochCache.lookup_verified(EpochMap.get(EpochCache.entries_of(ec), epoch), proof_hash),
    None{})
  EpochCache.get_or_compute_go(hit_val, ec, epoch, proof_hash, is_finalized, is_canonical, ticks)

# =============================================================================
# 4. FinalityWatermark & Exact Go 30-Deep Reorg Cap
# =============================================================================

type ReorgOutcome is Data:
  ReorgOk{}
  ErrFinalized{}
  ErrAboveFrontier{}
  ErrTooDeep{}

def Reorg.is_ok(+o: ReorgOutcome) -> Bool:
  match o:
    case ReorgOk{}:
      True{}
    case _:
      False{}

def ReorgOutcome.eq(+a: ReorgOutcome, +b: ReorgOutcome) -> Bool:
  match a b:
    case ReorgOk{} ReorgOk{}:
      True{}
    case ErrFinalized{} ErrFinalized{}:
      True{}
    case ErrAboveFrontier{} ErrAboveFrontier{}:
      True{}
    case ErrTooDeep{} ErrTooDeep{}:
      True{}
    case _ _:
      False{}

# Reference Go protocol/chain_bridge.go:483:
# rejects target > frontier or (frontier - target) > 30 (depth == 30 ALLOWED).
def Reorg.check_go(+frontier: Nat, +target: Nat) -> ReorgOutcome:
  Bool.pick(ReorgOutcome, Nat.is_gt(target, frontier),
    ErrAboveFrontier{},
    Bool.pick(ReorgOutcome, Nat.is_gt(Nat.sub(frontier, target), 30n),
      ErrTooDeep{},
      ReorgOk{}))

def Reorg.check_depth(+frontier: Nat, +target: Nat) -> ReorgOutcome:
  Bool.pick(ReorgOutcome, Nat.is_gt(target, frontier),
    ErrAboveFrontier{},
    Bool.pick(ReorgOutcome, Nat.is_gt(Nat.sub(frontier, target), 30n),
      ErrTooDeep{},
      ReorgOk{}))

# v2 reorg check guarded by the watermark (`FinalityWatermark::check_pop` in batch_committer.rs).
def Reorg.check(+frontier: Nat, +target: Nat, +finalized: Nat) -> ReorgOutcome:
  Bool.pick(ReorgOutcome, Nat.is_lt(target, finalized),
    ErrFinalized{},
    Reorg.check_depth(frontier, target))

def Watermark.advance(+cur: Nat, +h: Nat) -> Nat:
  Bool.pick(Nat, Nat.is_ge(h, cur), h, cur)

def Watermark.run_advances(+hs: +List<Nat>, +cur: Nat) -> Nat:
  match hs:
    case Nil{}:
      cur
    case Con{h, t}:
      Watermark.run_advances(t, Watermark.advance(cur, h))

# =============================================================================
# 5. Trace Query Envelope (for trace.bend & Rust parity tests)
# =============================================================================

type Query is Data:
  QDeleg{moms: +List<MomBatch>, unwind_steps: Nat, query_pillars: +List<Nat>}
  QElect{delegs: +List<PillarDeleg>, node_count: Nat, rand_count: Nat, seed: Nat}
  QPoints{left: Point, right: Point, cache: +List<PointEntry>, tick: Nat, is_finished: Bool, canon_end_hash: Nat, fresh: Point, del_tick: Nat, frontier_tick: Maybe<&2, Nat>, mult: Nat, proof_hash: Nat, fork_hash: Nat, epoch_ticks: +List<+List<PillarDeleg>>}
  QWatermark{advances: +List<Nat>, frontier: Nat, target: Nat}
