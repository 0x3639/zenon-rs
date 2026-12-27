import Base
import ./pool_recency.bend as M

# Deterministic trace printer for the pool_recency formal model, consumed by
# layer-local Rust differential parity tests in crates/zenon-chain/tests/bend_pool_recency.rs.
# Self-contained (depends only on Base and ./pool_recency.bend).
#
# Trace.one(q) format per Query variant:
#   QPool{stable_h, stable_bal, actions}
#     -> "pool h <frontier_h> bal <avail_bal> spend <spend> cnt <block_count> batches <batch_count> inserts"
#        ++ <" ok" | " refused">... (one for every PAInsert)
#   QAck{cfg, blocks}
#     -> "ack checks" ++ <" ok" | " noncanon" | " stale">... ++ " kept" ++ <" <addr>:<h>">...
#   QIbd{ps, updates, mom_h, ok, query_addrs}
#     -> "ibd eq <True|False> unc <n> views" ++ <" s:<h>:<hash>:<bal>" | " p:<h>:<bal>:<cnt>">...
#
# Trace.run(qs) joins each Trace.one(q) with " | " (empty string on Nil{}).

def Trace.ack_outcome(+o: M.AckOutcome) -> String:
  match o:
    case M.AckOk{}:
      "ok"
    case M.ErrNotCanonical{}:
      "noncanon"
    case M.ErrStaleSpork{}:
      "stale"

def Trace.ack_checks(+cfg: M.AckConfig, +bs: +List<M.FilterBlock>) -> String:
  match bs:
    case Nil{}:
      ""
    case Con{M.FilterBlock{_, _, emb, ack}, t}:
      " " ++ Trace.ack_outcome(M.AckReq.check(cfg, emb, ack)) ++ Trace.ack_checks(cfg, t)

def Trace.kept_blocks(+bs: +List<M.FilterBlock>) -> String:
  match bs:
    case Nil{}:
      ""
    case Con{M.FilterBlock{addr, h, _, _}, t}:
      " " ++ Nat.show(addr) ++ ":" ++ Nat.show(h) ++ Trace.kept_blocks(t)

def Trace.acct_view(+v: M.AcctView) -> String:
  match v:
    case M.ViewStable{h, hash, bal}:
      "s:" ++ Nat.show(h) ++ ":" ++ Nat.show(hash) ++ ":" ++ Nat.show(bal)
    case M.ViewPooled{h, bal, cnt}:
      "p:" ++ Nat.show(h) ++ ":" ++ Nat.show(bal) ++ ":" ++ Nat.show(cnt)

def Trace.same_view(+a: M.AcctView, +b: M.AcctView) -> Bool:
  match a b:
    case M.ViewStable{ha, hsa, ba} M.ViewStable{hb, hsb, bb}:
      Bool.and(Nat.is_eq(ha, hb), Bool.and(Nat.is_eq(hsa, hsb), Nat.is_eq(ba, bb)))
    case M.ViewPooled{ha, ba, ca} M.ViewPooled{hb, bb, cb}:
      Bool.and(Nat.is_eq(ha, hb), Bool.and(Nat.is_eq(ba, bb), Nat.is_eq(ca, cb)))
    case _ _:
      False{}

def Trace.all_views_eq(+fast: M.PoolSystem, +slow: M.PoolSystem, +addrs: +List<Nat>) -> Bool:
  match addrs:
    case Nil{}:
      True{}
    case Con{a, t}:
      Bool.and(Trace.same_view(M.PoolSystem.account_view(fast, a), M.PoolSystem.account_view(slow, a)), Trace.all_views_eq(fast, slow, t))

def Trace.views(+ps: M.PoolSystem, +addrs: +List<Nat>) -> String:
  match addrs:
    case Nil{}:
      ""
    case Con{a, t}:
      " " ++ Trace.acct_view(M.PoolSystem.account_view(ps, a)) ++ Trace.views(ps, t)

def Trace.insert_outcome(+ap: M.AcctPool, +act: M.PoolAction) -> String:
  match act:
    case M.PAInsert{b, force}:
      Bool.pick(String, M.PoolStepOut.is_ok(M.AcctPool.insert(ap, b, force)), " ok", " refused")
    case M.PAPop{}:
      ""
    case M.PARebase{_, _, _}:
      ""

def Trace.insert_outcomes(+acts: +List<M.PoolAction>, +ap: M.AcctPool) -> String:
  match acts:
    case Nil{}:
      ""
    case Con{a, t}:
      Trace.insert_outcome(ap, a) ++ Trace.insert_outcomes(t, M.AcctPool.apply_action(ap, a))

def Trace.one(+q: M.Query) -> String:
  match q:
    case M.QPool{sh, sb, actions}:
      +ap = M.AcctPool.run_actions(actions, M.AcctPool.init(sh, sb))
      "pool h " ++ Nat.show(M.AcctPool.frontier_h(ap)) ++ " bal " ++ Nat.show(M.AcctPool.avail_bal(ap)) ++ " spend " ++ Nat.show(M.AcctPool.pending_spend(ap)) ++ " cnt " ++ Nat.show(M.AcctPool.block_count(ap)) ++ " batches " ++ Nat.show(M.Batches.len(M.AcctPool.batches_of(ap))) ++ " inserts" ++ Trace.insert_outcomes(actions, M.AcctPool.init(sh, sb))
    case M.QAck{cfg, blocks}:
      +kept = M.AckReq.filter(cfg, blocks)
      "ack checks" ++ Trace.ack_checks(cfg, blocks) ++ " kept" ++ Trace.kept_blocks(kept)
    case M.QIbd{ps, updates, mom_h, ok, query_addrs}:
      +fast = M.PoolSystem.commit_momentum_fast(ps, updates, mom_h, ok)
      +slow = M.PoolSystem.commit_momentum_slow(ps, updates, mom_h, ok)
      +eq = Bool.and(Nat.is_eq(M.PoolSystem.uncommitted_count_of(fast), M.PoolSystem.uncommitted_count_of(slow)), Trace.all_views_eq(fast, slow, query_addrs))
      "ibd eq " ++ Bool.show(eq) ++ " unc " ++ Nat.show(M.PoolSystem.uncommitted_count_of(fast)) ++ " views" ++ Trace.views(fast, query_addrs)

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
