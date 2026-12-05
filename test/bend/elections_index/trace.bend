import Base
import ./elections_index.bend as M

# Deterministic trace printer for the elections_index formal model, consumed by
# layer-local Rust differential parity tests in
# crates/zenon-consensus/tests/bend_elections_index.rs.
# Self-contained (depends only on Base and ./elections_index.bend).
#
# Trace.one(q) format per Query variant:
#   QDeleg{moms, unwind_steps, query_pillars}
#     -> "deleg eq <True|False> fh <fh> sorted" ++ <" <name>:<prod>:<w>">...
#        ++ " ws" ++ <" <p>:<w>">...
#        ++ " uw_fh <uw_fh> uw_sorted" ++ <" <name>:<prod>:<w>">...
#   QElect{delegs, node_count, rand_count, seed}
#     -> "elect ga <ga_len> gb <gb_len> "
#        ++ ("err" | "ok draws <d> uniq <True|False> prods" ++ <" <name>:<w>">...)
#   QPoints{left, right, cache, tick, is_finished, canon_end_hash, fresh, del_tick, frontier_tick, mult, proof_hash, fork_hash, epoch_ticks}
#     -> "points la " ++ ("err" | "ok:<prev>:<end>:<w>:<exp>:<fac>")
#        ++ " res hit <True|False> end <eh>"
#        ++ " del lp <none|k> le <none|k> kept <k>"
#        ++ " ep <nc_hit>:<hit1>:<hit2>:<fk_hit>" ++ <" <name>:<w>">...
#   QWatermark{advances, frontier, target}
#     -> "watermark fin <fin> go <ok|fin|above|deep> zero <ok|fin|above|deep> v2 <ok|fin|above|deep>"
#
# Trace.run(qs) joins each Trace.one(q) with " | " (empty string on Nil{}).

def Trace.pds_full(+xs: +List<M.PillarDeleg>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{M.PillarDeleg{n, prod, w}, t}:
      " " ++ Nat.show(n) ++ ":" ++ Nat.show(prod) ++ ":" ++ Nat.show(w) ++ Trace.pds_full(t)

def Trace.pds_nw(+xs: +List<M.PillarDeleg>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{M.PillarDeleg{n, _, w}, t}:
      " " ++ Nat.show(n) ++ ":" ++ Nat.show(w) ++ Trace.pds_nw(t)

def Trace.weights(+ws: +List<M.NatEntry>, +qs: +List<Nat>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{p, t}:
      " " ++ Nat.show(p) ++ ":" ++ Nat.show(M.NatMap.get_or_zero(ws, p)) ++ Trace.weights(ws, t)

def Trace.elect_out(+o: M.ElectionOut) -> String:
  match o:
    case M.ErrNoActivePillars{}:
      "err"
    case M.ElectOk{prods, draws}:
      "ok draws " ++ Nat.show(draws) ++ " uniq " ++ Bool.show(M.PDList.unique_names(prods)) ++ " prods" ++ Trace.pds_nw(prods)

def Trace.point_out(+o: M.PointOut) -> String:
  match o:
    case M.ErrEndHashMismatch{}:
      "err"
    case M.PointOk{M.Point{ph, eh, tw, ex, fa}}:
      "ok:" ++ Nat.show(ph) ++ ":" ++ Nat.show(eh) ++ ":" ++ Nat.show(tw) ++ ":" ++ Nat.show(ex) ++ ":" ++ Nat.show(fa)

def Trace.pt_len(+xs: +List<M.PointEntry>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Trace.pt_len(t)

def Trace.cursor(+c: Maybe<&2, Nat>) -> String:
  match c:
    case None{}:
      "none"
    case Some{k}:
      Nat.show(k)

def Trace.reorg_outcome(+o: M.ReorgOutcome) -> String:
  match o:
    case M.ReorgOk{}:
      "ok"
    case M.ErrFinalized{}:
      "fin"
    case M.ErrAboveFrontier{}:
      "above"
    case M.ErrTooDeep{}:
      "deep"

def Trace.one(+q: M.Query) -> String:
  match q:
    case M.QDeleg{moms, unwind_steps, query_pillars}:
      +idx = M.DelegIdx.apply_moms(moms, M.DelegIdx.empty(), M.FullState.empty())
      +fs = M.FullState.apply_moms(moms, M.FullState.empty())
      +sorted = M.DelegIdx.compute_delegations(idx)
      +eq = M.SortPD.eq(sorted, M.FullState.compute_delegations(fs))
      +uw = M.DelegIdx.unwind_n(unwind_steps, idx)
      "deleg eq " ++ Bool.show(eq) ++ " fh " ++ Nat.show(M.DelegIdx.fh_of(idx)) ++ " sorted" ++ Trace.pds_full(sorted) ++ " ws" ++ Trace.weights(M.DelegIdx.ws_of(idx), query_pillars) ++ " uw_fh " ++ Nat.show(M.DelegIdx.fh_of(uw)) ++ " uw_sorted" ++ Trace.pds_full(M.DelegIdx.compute_delegations(uw))
    case M.QElect{delegs, node_count, rand_count, seed}:
      +sp = M.Election.filter_by_weight(delegs, node_count)
      +out = M.Election.select_producers(delegs, node_count, rand_count, seed)
      "elect ga " ++ Nat.show(M.SortPD.len(M.SplitPD.ga_of(sp))) ++ " gb " ++ Nat.show(M.SortPD.len(M.SplitPD.gb_of(sp))) ++ " " ++ Trace.elect_out(out)
    case M.QPoints{left, right, cache, tick, is_finished, canon_end_hash, fresh, del_tick, frontier_tick, mult, proof_hash, fork_hash, epoch_ticks}:
      +la = M.Point.left_append(right, left)
      +ro = M.PointsCache.resolve(cache, tick, is_finished, canon_end_hash, fresh)
      +ps1 = M.PointsState.delete_momentum(M.PointsState{cache, cache, Some{tick}, Some{Nat.div(tick, mult)}}, del_tick, frontier_tick, mult)
      +ec0 = M.EpochCache.on_delete_momentum(M.EpochCache.empty())
      +r_nc = M.EpochCache.get_or_compute(ec0, 0n, fork_hash, True{}, False{}, epoch_ticks)
      +r1 = M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(r_nc), 0n, proof_hash, True{}, True{}, epoch_ticks)
      +r2 = M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(r1), 0n, proof_hash, True{}, True{}, epoch_ticks)
      +r_fk = M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(r1), 0n, fork_hash, True{}, False{}, epoch_ticks)
      "points la " ++ Trace.point_out(la) ++ " res hit " ++ Bool.show(M.ResolveOut.hit_of(ro)) ++ " end " ++ Nat.show(M.Point.end_hash_of(M.ResolveOut.pt_of(ro))) ++ " del lp " ++ Trace.cursor(M.PointsState.last_period_of(ps1)) ++ " le " ++ Trace.cursor(M.PointsState.last_epoch_of(ps1)) ++ " kept " ++ Nat.show(Trace.pt_len(M.PointsState.periods_of(ps1))) ++ " ep " ++ Bool.show(M.EpochLookupOut.hit_of(r_nc)) ++ ":" ++ Bool.show(M.EpochLookupOut.hit_of(r1)) ++ ":" ++ Bool.show(M.EpochLookupOut.hit_of(r2)) ++ ":" ++ Bool.show(M.EpochLookupOut.hit_of(r_fk)) ++ Trace.pds_nw(M.EpochLookupOut.delegs_of(r2))
    case M.QWatermark{advances, frontier, target}:
      +fin = M.Watermark.run_advances(advances, 0n)
      +go_o = M.Reorg.check_go(frontier, target)
      +z_o = M.Reorg.check(frontier, target, 0n)
      +v2_o = M.Reorg.check(frontier, target, fin)
      "watermark fin " ++ Nat.show(fin) ++ " go " ++ Trace.reorg_outcome(go_o) ++ " zero " ++ Trace.reorg_outcome(z_o) ++ " v2 " ++ Trace.reorg_outcome(v2_o)

def Trace.join(+qs: +List<M.Query>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{q, Nil{}}:
      Trace.one(q)
    case Con{q, Con{q2, rest}}:
      Trace.one(q) ++ " | " ++ Trace.join(Con{q2, rest})

def Trace.run(+qs: +List<M.Query>) -> String:
  Trace.join(qs)
