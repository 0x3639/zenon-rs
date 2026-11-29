import Base
import ../ledger/ledger.bend as L
import ./rewards.bend as R

# The rule: Zenon's epoch reward distribution and delegation accounting enforce
# dynamic delegation weight conservation (<= total ZNN supply), re-delegation
# replacement without locking ZNN, per-epoch delegation snapshots (H1.2),
# active-pillar & percentage-bound validation, EpochRewardTermsSpork split
# protection (M3.2), produced/expected Pillar delegation scaling (M3.3),
# zero rewards after revocation or when ineligible (including wired Sentinel
# >90% uptime, M3.1), exact two-pool Pillar split, Pillar/Sentinel/Stake epoch
# budget caps across multi-epoch settlements (H1.1: spork-gated max_ep_per_call
# cap + no-op when not due), three independent epoch ratchets, and per-contract
# isolated claim-once CollectReward payouts (H1.3).

# Readings
# --------

def dels_of(+s: R.State) -> +List<R.Delegation>:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      dels

def znn_of(+s: R.State) -> +List<Nat>:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      znn

def entities_of(+s: R.State) -> +List<R.Entity>:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      es

def terms_of(+s: R.State) -> +List<R.TermsEntry>:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      terms

def deposits_of(+s: R.State) -> R.Deposits:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      deps

def spork_dp_of(+s: R.State) -> Bool:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      sdp

def max_ep_of(+s: R.State) -> Nat:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      mep

def payouts_after(+o: R.Out, +other: +List<Nat>) -> +List<Nat>:
  match o:
    case R.Refused{}:
      other
    case R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}}:
      pay

def drain_again(+c: R.Claimed, +acc: Nat) -> R.Claimed:
  match c:
    case R.NoReward{}:
      R.NoReward{}
    case R.Paid{amt, deps}:
      R.Bal.drain(acc, deps)

def undel_has_backer(+u: R.Undel, +backer: Nat) -> Bool:
  match u:
    case R.NoDel{}:
      False{}
    case R.Undone{p, ds}:
      R.Dels.has_backer(backer, ds)

def undel_weight(+u: R.Undel, +backer: Nat, +znn: +List<Nat>, +old: Nat) -> Nat:
  match u:
    case R.NoDel{}:
      old
    case R.Undone{p, ds}:
      Nat.add(R.Dels.total_weight(ds, znn), L.Bal.get(backer, znn))

def not_updated(+r: R.EntOut) -> Bool:
  match r:
    case R.NoEnt{}:
      True{}
    case R.UpdatedEnt{es}:
      False{}

def entity_owned_by(+es: +List<R.Entity>, +want: Nat, +caller: Nat) -> Bool:
  match es:
    case Nil{}:
      False{}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      Bool.pick(Bool, Nat.is_eq(id, want), Nat.is_eq(caller, owner), entity_owned_by(t, want, caller))

def entity_active(+es: +List<R.Entity>, +want: Nat) -> Bool:
  match es:
    case Nil{}:
      False{}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      Bool.pick(Bool, Nat.is_eq(id, want), active, entity_active(t, want))

def active_after_revoke(+r: R.EntOut, +want: Nat) -> Bool:
  match r:
    case R.NoEnt{}:
      False{}
    case R.UpdatedEnt{es}:
      entity_active(es, want)

# Delegation conservation, re-delegation, and validation
# ------------------------------------------------------

# LAW 1. Account ZNN balances are strictly conserved across every sequence of
# actions (delegating never locks, transfers, or mints ZNN).
law znn_balances_conserved:
  for +as: +List<R.Action>
  for +s: R.State
  {R.total_znn(R.run(as, s)) == R.total_znn(s) : Nat}

# LAW 2. Unique backer entries (at most one active Delegation per backer) are
# preserved across every sequence of actions, including Delegate, re-Delegate,
# and Undelegate.
law unique_backers_preserved:
  for +as: +List<R.Action>
  for +s: R.State
  for uniq: {R.Dels.unique_backers(dels_of(s)) == True{} : Bool}
  {R.Dels.unique_backers(dels_of(R.run(as, s))) == True{} : Bool}

# LAW 3. Delegation weight conservation: whenever each backer appears at most
# once in dels, total dynamically computed delegated ZNN weight never exceeds
# total account ZNN supply.
law delegation_weight_bounded_by_znn:
  for +ds: +List<R.Delegation>
  for +znn: +List<Nat>
  for uniq: {R.Dels.unique_backers(ds) == True{} : Bool}
  {Nat.is_le(R.Dels.total_weight(ds, znn), L.Bal.sum(znn)) == True{} : Bool}

# LAW 4. Re-delegating an already-delegated backer points it at the new pillar
# without duplicating its ZNN weight (total delegated weight is unchanged).
law redelegate_sets_target_pillar:
  for +ds: +List<R.Delegation>
  for +backer: Nat
  for +new_p: Nat
  {R.Dels.pillar_of(backer, R.Dels.set(ds, backer, new_p)) == Some{new_p} : Maybe<&2, Nat>}

law redelegate_preserves_total_weight:
  for +ds: +List<R.Delegation>
  for +znn: +List<Nat>
  for +backer: Nat
  for +new_p: Nat
  for has: {R.Dels.has_backer(backer, ds) == True{} : Bool}
  {R.Dels.total_weight(R.Dels.set(ds, backer, new_p), znn) == R.Dels.total_weight(ds, znn) : Nat}

# LAW 5. Undelegating removes the backer's entry completely and subtracts its
# exact ZNN balance from total delegated weight (zero ghost weight).
law undelegate_removes_backer:
  for +ds: +List<R.Delegation>
  for +backer: Nat
  for uniq: {R.Dels.unique_backers(ds) == True{} : Bool}
  {undel_has_backer(R.Dels.remove(ds, backer), backer) == False{} : Bool}

law undelegate_subtracts_weight:
  for +ds: +List<R.Delegation>
  for +znn: +List<Nat>
  for +backer: Nat
  {undel_weight(R.Dels.remove(ds, backer), backer, znn, R.Dels.total_weight(ds, znn)) == R.Dels.total_weight(ds, znn) : Nat}

# LAW 6. Delegating to a revoked or non-existent pillar is always refused.
law delegate_revoked_pillar_refused:
  for +s: R.State
  for +backer: Nat
  for +pillar: Nat
  for dead: {R.Entities.is_active_pillar(entities_of(s), pillar) == False{} : Bool}
  {R.step(s, R.Delegate{backer, pillar}) == R.Refused{} : R.Out}

# Pillar percentage validation, production invariant, and terms validity
# ----------------------------------------------------------------------

# LAW 7. UpdatePillar refuses give_block > 100 or give_del > 100.
law invalid_pillar_give_block_refused:
  for +s: R.State
  for +id: Nat
  for +caller: Nat
  for +gb: Nat
  for +gd: Nat
  for over: {Nat.is_gt(gb, 100n) == True{} : Bool}
  {R.step(s, R.UpdatePillar{id, caller, gb, gd}) == R.Refused{} : R.Out}

law invalid_pillar_give_del_refused:
  for +s: R.State
  for +id: Nat
  for +caller: Nat
  for +gb: Nat
  for +gd: Nat
  for over: {Nat.is_gt(gd, 100n) == True{} : Bool}
  {R.step(s, R.UpdatePillar{id, caller, gb, gd}) == R.Refused{} : R.Out}

# LAW 8. Valid pillar percentages (<= 100), valid production (produced <= expected),
# and valid scheduled reward terms (<= 100) are preserved across every sequence.
law valid_pcts_preserved:
  for +as: +List<R.Action>
  for +s: R.State
  for vp: {R.Entities.valid_pcts(entities_of(s)) == True{} : Bool}
  {R.Entities.valid_pcts(entities_of(R.run(as, s))) == True{} : Bool}

law valid_prod_preserved:
  for +as: +List<R.Action>
  for +s: R.State
  for vpr: {R.Entities.valid_prod(entities_of(s)) == True{} : Bool}
  {R.Entities.valid_prod(entities_of(R.run(as, s))) == True{} : Bool}

law terms_valid_pcts_preserved:
  for +as: +List<R.Action>
  for +s: R.State
  for vp: {R.Entities.valid_pcts(entities_of(s)) == True{} : Bool}
  for vt: {R.Terms.valid_pcts(terms_of(s)) == True{} : Bool}
  {R.Terms.valid_pcts(terms_of(R.run(as, s))) == True{} : Bool}

# Entity eligibility, revocation, expected==0, and wired Sentinel >90% uptime
# ---------------------------------------------------------------------------

# LAW 9. Any entity revoked in an earlier epoch (rev_ep == Some{re} with
# ep > re) receives zero reward across Pillar, Sentinel, and Stake pools.
law post_revocation_pillar_block_zero:
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +re: Nat
  for +eligible: Bool
  for +weight: Nat
  for +expected: Nat
  for +asecs: Nat
  for +edur: Nat
  for +gb: Nat
  for +gd: Nat
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  for after: {Nat.is_gt(ep, re) == True{} : Bool}
  {R.Entity.pillar_block_reward(R.Entity{id, role, owner, False{}, Some{re}, eligible, weight, expected, asecs, edur, gb, gd}, ep, budget, total_w) == 0n : Nat}

law post_revocation_pillar_del_zero:
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +re: Nat
  for +eligible: Bool
  for +weight: Nat
  for +expected: Nat
  for +asecs: Nat
  for +edur: Nat
  for +gb: Nat
  for +gd: Nat
  for +ds: +List<R.Delegation>
  for +znn: +List<Nat>
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  for after: {Nat.is_gt(ep, re) == True{} : Bool}
  {R.Entity.pillar_del_reward(R.Entity{id, role, owner, False{}, Some{re}, eligible, weight, expected, asecs, edur, gb, gd}, ds, znn, ep, budget, total_w) == 0n : Nat}

law post_revocation_pool_zero:
  for +k: R.Role
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +re: Nat
  for +eligible: Bool
  for +weight: Nat
  for +expected: Nat
  for +asecs: Nat
  for +edur: Nat
  for +gb: Nat
  for +gd: Nat
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  for after: {Nat.is_gt(ep, re) == True{} : Bool}
  {R.Entity.pool_reward(k, R.Entity{id, role, owner, False{}, Some{re}, eligible, weight, expected, asecs, edur, gb, gd}, ep, budget, total_w) == 0n : Nat}

# LAW 10. A pre-revoked entity (active == False, rev_ep == None) or an
# ineligible entity (eligible == False) always receives zero reward.
law pre_revoked_pool_zero:
  for +k: R.Role
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +eligible: Bool
  for +weight: Nat
  for +expected: Nat
  for +asecs: Nat
  for +edur: Nat
  for +gb: Nat
  for +gd: Nat
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  {R.Entity.pool_reward(k, R.Entity{id, role, owner, False{}, None{}, eligible, weight, expected, asecs, edur, gb, gd}, ep, budget, total_w) == 0n : Nat}

law ineligible_pool_zero:
  for +k: R.Role
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +active: Bool
  for +rev_ep: Maybe<&2, Nat>
  for +weight: Nat
  for +expected: Nat
  for +asecs: Nat
  for +edur: Nat
  for +gb: Nat
  for +gd: Nat
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  {R.Entity.pool_reward(k, R.Entity{id, role, owner, active, rev_ep, False{}, weight, expected, asecs, edur, gb, gd}, ep, budget, total_w) == 0n : Nat}

# LAW 11 (M3.3, pillars.go:659). A Pillar with expected == 0 receives zero
# BlockReward and zero DelegationReward.
law zero_expected_pillar_block_zero:
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +active: Bool
  for +rev_ep: Maybe<&2, Nat>
  for +eligible: Bool
  for +weight: Nat
  for +asecs: Nat
  for +edur: Nat
  for +gb: Nat
  for +gd: Nat
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  {R.Entity.pillar_block_reward(R.Entity{id, role, owner, active, rev_ep, eligible, weight, 0n, asecs, edur, gb, gd}, ep, budget, total_w) == 0n : Nat}

law zero_expected_pillar_del_zero:
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +active: Bool
  for +rev_ep: Maybe<&2, Nat>
  for +eligible: Bool
  for +weight: Nat
  for +asecs: Nat
  for +edur: Nat
  for +gb: Nat
  for +gd: Nat
  for +ds: +List<R.Delegation>
  for +znn: +List<Nat>
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  {R.Entity.pillar_del_reward(R.Entity{id, role, owner, active, rev_ep, eligible, weight, 0n, asecs, edur, gb, gd}, ds, znn, ep, budget, total_w) == 0n : Nat}

# LAW 12 (M3.1, sentinel.go:254). Sentinel strict >90% uptime threshold is
# wired directly into Entity.pool_weight / Entity.pool_reward / SettleSentinel:
# exact 90% (9*k out of 10*k) always earns 0.
law sentinel_exact_90_pct_ineligible:
  for +k: Nat
  {R.Sentinel.uptime_ok(Nat.mul(9n, k), Nat.mul(10n, k)) == False{} : Bool}

law sentinel_exact_90_pct_pool_zero:
  for +id: Nat
  for +role: R.Role
  for +owner: Nat
  for +active: Bool
  for +rev_ep: Maybe<&2, Nat>
  for +eligible: Bool
  for +weight: Nat
  for +expected: Nat
  for +k: Nat
  for +gb: Nat
  for +gd: Nat
  for +ep: Nat
  for +budget: Nat
  for +total_w: Nat
  {R.Entity.pool_reward(R.Sentinel{}, R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, Nat.mul(9n, k), Nat.mul(10n, k), gb, gd}, ep, budget, total_w) == 0n : Nat}

def sentinel_uptime_start() -> R.State:
  R.State{Nil{}, Nil{}, Nil{}, [R.Entity{0n, R.Sentinel{}, 0n, True{}, None{}, True{}, 1n, 0n, 1n, 1n, 0n, 0n}, R.Entity{1n, R.Sentinel{}, 1n, True{}, None{}, True{}, 1n, 0n, 9n, 10n, 0n, 0n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, False{}, 2n}

law sentinel_uptime_wired_in_settle:
  {R.Deposits.get(R.Sentinel{}, deposits_of(R.run([R.AdvanceEpoch{}, R.SettleSentinel{4n}], sentinel_uptime_start()))) == [4n] : +List<Nat>}

# Two-pool Pillar split & epoch budget caps
# -----------------------------------------

# LAW 13. Exact two-pool Pillar split (pillars.go:554-569): whenever
# give_block <= 100 and give_del <= 100, owner_share + backer_share equals
# block_r + del_r exactly (no silent clamping, no over-distribution).
law pillar_split_exact:
  for +block_r: Nat
  for +del_r: Nat
  for +gb: Nat
  for +gd: Nat
  for ok_gb: {Nat.is_le(gb, 100n) == True{} : Bool}
  for ok_gd: {Nat.is_le(gd, 100n) == True{} : Bool}
  {Nat.add(R.Pillar.owner_share(block_r, del_r, gb, gd), R.Pillar.backer_share(block_r, del_r, gb, gd)) == Nat.add(block_r, del_r) : Nat}

# LAW 14. Pillar epoch budget cap (with EpochRewardTermsSpork resolution and
# produced/expected delegation scaling): settling Pillars adds at most
# block_budget + del_budget to Pillar deposits.
law pillar_budget_cap:
  for +ep: Nat
  for +es: +List<R.Entity>
  for +bb: Nat
  for +db: Nat
  for +ds: +List<R.Delegation>
  for +znn: +List<Nat>
  for +spork_terms: Bool
  for +terms: +List<R.TermsEntry>
  for +deps: +List<Nat>
  for vp: {R.Entities.valid_pcts(es) == True{} : Bool}
  for vpr: {R.Entities.valid_prod(es) == True{} : Bool}
  for vt: {R.Terms.valid_pcts(terms) == True{} : Bool}
  {Nat.is_le(L.Bal.sum(R.Rewards.settle_pillars(ep, es, bb, R.Entities.total_block_weight(es, ep), db, R.Entities.total_del_weight(es, ds, znn, ep), ds, znn, spork_terms, terms, deps)), Nat.add(Nat.add(bb, db), L.Bal.sum(deps))) == True{} : Bool}

# LAW 15. Sentinel epoch budget cap: settling Sentinels adds at most budget.
law sentinel_budget_cap:
  for +ep: Nat
  for +es: +List<R.Entity>
  for +budget: Nat
  for +deps: +List<Nat>
  {Nat.is_le(L.Bal.sum(R.Rewards.settle_pool(R.Sentinel{}, ep, es, budget, R.Entities.total_pool_weight(R.Sentinel{}, es, ep), deps)), Nat.add(budget, L.Bal.sum(deps))) == True{} : Bool}

# LAW 16. Stake epoch budget cap: settling Stakes adds at most budget.
law stake_budget_cap:
  for +ep: Nat
  for +es: +List<R.Entity>
  for +budget: Nat
  for +deps: +List<Nat>
  {Nat.is_le(L.Bal.sum(R.Rewards.settle_pool(R.Stake{}, ep, es, budget, R.Entities.total_pool_weight(R.Stake{}, es, ep), deps)), Nat.add(budget, L.Bal.sum(deps))) == True{} : Bool}

# LAW 17. Global budget invariant across arbitrary multi-epoch settlements:
# starting from valid percentages, valid production (produced <= expected),
# valid scheduled terms, and total_rewards <= budget_total, every sequence
# of actions preserves total_rewards <= budget_total.
law total_rewards_bounded_by_budget:
  for +as: +List<R.Action>
  for +s: R.State
  for vp: {R.Entities.valid_pcts(entities_of(s)) == True{} : Bool}
  for vpr: {R.Entities.valid_prod(entities_of(s)) == True{} : Bool}
  for vt: {R.Terms.valid_pcts(terms_of(s)) == True{} : Bool}
  for ok: {Nat.is_le(R.total_rewards(s), R.budget_of(s)) == True{} : Bool}
  {Nat.is_le(R.total_rewards(R.run(as, s)), R.budget_of(R.run(as, s))) == True{} : Bool}

# LAW 18. Cumulative claimed payouts never exceed cumulative authorized budgets.
law payouts_bounded_by_budget:
  for +as: +List<R.Action>
  for +s: R.State
  for vp: {R.Entities.valid_pcts(entities_of(s)) == True{} : Bool}
  for vpr: {R.Entities.valid_prod(entities_of(s)) == True{} : Bool}
  for vt: {R.Terms.valid_pcts(terms_of(s)) == True{} : Bool}
  for ok: {Nat.is_le(R.total_rewards(s), R.budget_of(s)) == True{} : Bool}
  {Nat.is_le(R.payouts_of(R.run(as, s)), R.budget_of(R.run(as, s))) == True{} : Bool}

# Claim-once per-contract isolated CollectReward (H1.3, common.go:168-215)
# ------------------------------------------------------------------------

# LAW 19. No double-claim: draining an account's per-contract RewardDeposit
# leaves 0 so an immediate second drain is always NoReward (refused).
law no_double_claim:
  for +deps: +List<Nat>
  for +acc: Nat
  {drain_again(R.Bal.drain(acc, deps), acc) == R.NoReward{} : R.Claimed}

# LAW 20. Collecting when that contract's deposit is zero is always refused.
law collect_zero_refused:
  for +s: R.State
  for +role: R.Role
  for +acc: Nat
  for zero: {L.Bal.get(acc, R.Deposits.get(role, deposits_of(s))) == 0n : Nat}
  {R.step(s, R.Collect{role, acc}) == R.Refused{} : R.Out}

# LAW 21. Collect conserves total rewards (claimed payouts + all contract deposits).
law collect_conserves_rewards:
  for +s: R.State
  for +role: R.Role
  for +acc: Nat
  {R.total_rewards(R.apply(s, R.Collect{role, acc})) == R.total_rewards(s) : Nat}

# LAW 22. Whenever Collect is accepted, payouts afterwards equal payouts before
# with the exact accumulated deposit for that contract credited to the claimant.
law collect_credits_exact_amount:
  for +znn: +List<Nat>
  for +dels: +List<R.Delegation>
  for +snaps: +List<R.EpochSnap>
  for +es: +List<R.Entity>
  for +terms: +List<R.TermsEntry>
  for +ce: Nat
  for +pe: Nat
  for +se: Nat
  for +ste: Nat
  for +deps: R.Deposits
  for +pay: +List<Nat>
  for +bt: Nat
  for +sdp: Bool
  for +st: Bool
  for +mep: Nat
  for +role: R.Role
  for +acc: Nat
  {payouts_after(R.step(R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}, R.Collect{role, acc}), L.Bal.credit(acc, pay, L.Bal.get(acc, R.Deposits.get(role, deps)))) == L.Bal.credit(acc, pay, L.Bal.get(acc, R.Deposits.get(role, deps))) : +List<Nat>}

# LAW 23 (H1.3). Per-contract RewardDeposit isolation: collecting from role1
# never alters the deposit table of any distinct contract role2.
law collect_role_isolation:
  for +s: R.State
  for +r1: R.Role
  for +r2: R.Role
  for +acc: Nat
  for diff: {R.Role.is_eq(r1, r2) == False{} : Bool}
  {R.Deposits.get(r2, deposits_of(R.apply(s, R.Collect{r1, acc}))) == R.Deposits.get(r2, deposits_of(s)) : +List<Nat>}

# Multi-epoch settlement loops, spork cap, ratchets, and revocation (H1.1)
# ------------------------------------------------------------------------

# LAW 24. All three contract epoch ratchets (Pillar, Sentinel, Stake) are
# monotonically non-decreasing across every sequence of actions.
law pillar_epoch_monotonic:
  for +as: +List<R.Action>
  for +s: R.State
  {Nat.is_ge(R.pillar_ep_of(R.run(as, s)), R.pillar_ep_of(s)) == True{} : Bool}

law sentinel_epoch_monotonic:
  for +as: +List<R.Action>
  for +s: R.State
  {Nat.is_ge(R.sentinel_ep_of(R.run(as, s)), R.sentinel_ep_of(s)) == True{} : Bool}

law stake_epoch_monotonic:
  for +as: +List<R.Action>
  for +s: R.State
  {Nat.is_ge(R.stake_ep_of(R.run(as, s)), R.stake_ep_of(s)) == True{} : Bool}

# LAW 25 (H1.1, pillars.go:713-724, sentinel.go:323-334). When no epoch is due
# (ep >= cur_epoch), SettlePillar / SettleSentinel / SettleStake return
# Accepted{s} (no-op success, never mutating state or reverting).
law settle_pillar_not_due_noop:
  for +s: R.State
  for +bb: Nat
  for +db: Nat
  for early: {Nat.is_ge(R.pillar_ep_of(s), R.cur_epoch_of(s)) == True{} : Bool}
  {R.step(s, R.SettlePillar{bb, db}) == R.Accepted{s} : R.Out}

law settle_sentinel_not_due_noop:
  for +s: R.State
  for +budget: Nat
  for early: {Nat.is_ge(R.sentinel_ep_of(s), R.cur_epoch_of(s)) == True{} : Bool}
  {R.step(s, R.SettleSentinel{budget}) == R.Accepted{s} : R.Out}

law settle_stake_not_due_noop:
  for +s: R.State
  for +budget: Nat
  for early: {Nat.is_ge(R.stake_ep_of(s), R.cur_epoch_of(s)) == True{} : Bool}
  {R.step(s, R.SettleStake{budget}) == R.Accepted{s} : R.Out}

# LAW 26 (H1.1). Settling never advances a contract ratchet past cur_epoch.
law settle_pillar_never_exceeds_cur_epoch:
  for +s: R.State
  for +bb: Nat
  for +db: Nat
  for ok: {Nat.is_le(R.pillar_ep_of(s), R.cur_epoch_of(s)) == True{} : Bool}
  {Nat.is_le(R.pillar_ep_of(R.apply(s, R.SettlePillar{bb, db})), R.cur_epoch_of(s)) == True{} : Bool}

# LAW 27 (H1.1). When DynamicPlasmaSpork is active (spork_dp == True), a single
# Settle* call settles at most max_ep_per_call epochs.
law settle_pillar_post_spork_capped:
  for +s: R.State
  for +bb: Nat
  for +db: Nat
  for enf: {spork_dp_of(s) == True{} : Bool}
  {Nat.is_le(R.pillar_ep_of(R.apply(s, R.SettlePillar{bb, db})), Nat.add(R.pillar_ep_of(s), max_ep_of(s))) == True{} : Bool}

law settle_sentinel_post_spork_capped:
  for +s: R.State
  for +budget: Nat
  for enf: {spork_dp_of(s) == True{} : Bool}
  {Nat.is_le(R.sentinel_ep_of(R.apply(s, R.SettleSentinel{budget})), Nat.add(R.sentinel_ep_of(s), max_ep_of(s))) == True{} : Bool}

law settle_stake_post_spork_capped:
  for +s: R.State
  for +budget: Nat
  for enf: {spork_dp_of(s) == True{} : Bool}
  {Nat.is_le(R.stake_ep_of(R.apply(s, R.SettleStake{budget})), Nat.add(R.stake_ep_of(s), max_ep_of(s))) == True{} : Bool}

# LAW 28 (H1.1). Before DynamicPlasmaSpork (spork_dp == False), a single
# SettlePillar drains all due epochs in one call (pillar_ep == cur_epoch).
law settle_pillar_pre_spork_drains_all:
  for +s: R.State
  for +bb: Nat
  for +db: Nat
  for pre: {spork_dp_of(s) == False{} : Bool}
  for ok: {Nat.is_le(R.pillar_ep_of(s), R.cur_epoch_of(s)) == True{} : Bool}
  {R.pillar_ep_of(R.apply(s, R.SettlePillar{bb, db})) == R.cur_epoch_of(s) : Nat}

# LAW 29. Settling Pillar advances pillar_ep by Settle.count while leaving
# sentinel_ep and stake_ep unchanged.
law settle_pillar_advances_independently:
  for +s: R.State
  for +bb: Nat
  for +db: Nat
  {Bool.and(Nat.is_eq(R.pillar_ep_of(R.apply(s, R.SettlePillar{bb, db})), Nat.add(R.pillar_ep_of(s), R.Settle.count(spork_dp_of(s), max_ep_of(s), R.pillar_ep_of(s), R.cur_epoch_of(s)))), Bool.and(Nat.is_eq(R.sentinel_ep_of(R.apply(s, R.SettlePillar{bb, db})), R.sentinel_ep_of(s)), Nat.is_eq(R.stake_ep_of(R.apply(s, R.SettlePillar{bb, db})), R.stake_ep_of(s)))) == True{} : Bool}

# LAW 30. Only an entity's owner can revoke it; only an active entity can be
# revoked; and any accepted revocation sets the entity inactive.
law revoke_only_by_owner:
  for +es: +List<R.Entity>
  for +want: Nat
  for +caller: Nat
  for +ce: Nat
  {Bool.or(entity_owned_by(es, want, caller), not_updated(R.Entities.revoke(es, want, caller, ce))) == True{} : Bool}

law revoke_only_when_active:
  for +es: +List<R.Entity>
  for +want: Nat
  for +caller: Nat
  for +ce: Nat
  {Bool.or(entity_active(es, want), not_updated(R.Entities.revoke(es, want, caller, ce))) == True{} : Bool}

law revoke_sets_inactive:
  for +es: +List<R.Entity>
  for +want: Nat
  for +caller: Nat
  for +ce: Nat
  {active_after_revoke(R.Entities.revoke(es, want, caller, ce), want) == False{} : Bool}

# Snapshot, EpochRewardTermsSpork, produced/expected factor, and lifecycle stories
# --------------------------------------------------------------------------------

# LAW 31 (H1.2). Per-epoch delegation snapshot: a backer who delegates during
# epoch 0, closes epoch 0, and undelegates before SettlePillar STILL receives
# epoch 0's delegation reward (4) from the epoch-0 snapshot.
def snap_story_start() -> R.State:
  R.State{[0n, 2n], Nil{}, Nil{}, [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 100n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, False{}, 2n}

law settle_uses_epoch_snapshot:
  {R.Deposits.get(R.Pillar{}, deposits_of(R.run([R.Delegate{1n, 0n}, R.AdvanceEpoch{}, R.Undelegate{1n}, R.SettlePillar{0n, 4n}], snap_story_start()))) == [0n, 4n] : +List<Nat>}

# LAW 32 (M3.2). EpochRewardTermsSpork protects unsettled epochs: updating
# Pillar 0's split from (0, 100) to (0, 0) in epoch 1 preserves (0, 100) for
# epochs 0 and 1 (backer 1 earns 4 + 4 = 8) and applies (0, 0) starting at
# epoch 2 (owner 0 earns 4).
def terms_story_start() -> R.State:
  R.State{[0n, 2n], [R.Delegation{1n, 0n}], Nil{}, [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 100n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, True{}, 2n}

law epoch_reward_terms_protects_unsettled_epoch:
  {R.Deposits.get(R.Pillar{}, deposits_of(R.run([R.AdvanceEpoch{}, R.UpdatePillar{0n, 0n, 0n, 0n}, R.SettlePillar{0n, 4n}, R.AdvanceEpoch{}, R.AdvanceEpoch{}, R.SettlePillar{0n, 4n}], terms_story_start()))) == [4n, 8n] : +List<Nat>}

# LAW 33 (M3.3). Pillar produced/expected momentum factor scales DelegationReward:
# Pillar 0 (produced=1, expected=2, 50% uptime) earns 2 while Pillar 1
# (produced=2, expected=2, 100% uptime) with equal delegation weight earns 4.
def prod_story_start() -> R.State:
  R.State{[0n, 2n, 2n, 0n], [R.Delegation{1n, 0n}, R.Delegation{2n, 1n}], Nil{}, [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 1n, 2n, 0n, 0n, 0n, 0n}, R.Entity{1n, R.Pillar{}, 3n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 0n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, False{}, 2n}

law pillar_produced_expected_factor_story:
  {R.Deposits.get(R.Pillar{}, deposits_of(R.run([R.AdvanceEpoch{}, R.SettlePillar{0n, 8n}], prod_story_start()))) == [2n, 0n, 0n, 4n] : +List<Nat>}

# Full-state end-to-end epoch lifecycle story
# -------------------------------------------

def story_entities() -> +List<R.Entity>:
  [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 50n}, R.Entity{1n, R.Pillar{}, 3n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 0n}, R.Entity{2n, R.Sentinel{}, 4n, True{}, None{}, True{}, 1n, 0n, 1n, 1n, 0n, 0n}, R.Entity{3n, R.Sentinel{}, 5n, True{}, None{}, True{}, 1n, 0n, 9n, 10n, 0n, 0n}, R.Entity{4n, R.Stake{}, 0n, True{}, None{}, True{}, 1n, 0n, 0n, 0n, 0n, 0n}]

def story_start() -> R.State:
  R.State{[0n, 2n, 1n, 0n, 0n, 1n], Nil{}, Nil{}, story_entities(), Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, True{}, True{}, 2n}

def story_end_entities() -> +List<R.Entity>:
  [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 50n, 100n}, R.Entity{1n, R.Pillar{}, 3n, False{}, Some{0n}, True{}, 2n, 2n, 0n, 0n, 0n, 0n}, R.Entity{2n, R.Sentinel{}, 4n, True{}, None{}, True{}, 1n, 0n, 1n, 1n, 0n, 0n}, R.Entity{3n, R.Sentinel{}, 5n, True{}, None{}, True{}, 1n, 0n, 9n, 10n, 0n, 0n}, R.Entity{4n, R.Stake{}, 0n, True{}, None{}, True{}, 1n, 0n, 0n, 0n, 0n, 0n}]

def story_end_snaps() -> +List<R.EpochSnap>:
  [R.EpochSnap{2n, [R.Delegation{2n, 0n}], [0n, 2n, 1n, 0n, 0n, 1n]}, R.EpochSnap{1n, [R.Delegation{2n, 0n}], [0n, 2n, 1n, 0n, 0n, 1n]}, R.EpochSnap{0n, [R.Delegation{1n, 0n}, R.Delegation{2n, 0n}], [0n, 2n, 1n, 0n, 0n, 1n]}]

def story_end_terms() -> +List<R.TermsEntry>:
  [R.TermsEntry{0n, 0n, 0n, 50n}, R.TermsEntry{0n, 1n, 50n, 100n}]

def story_expected() -> R.State:
  R.State{[0n, 2n, 1n, 0n, 0n, 1n], [R.Delegation{2n, 0n}], story_end_snaps(), story_end_entities(), story_end_terms(), 3n, 2n, 2n, 2n, R.Deposits{[0n, 0n, 0n, 0n], [0n, 0n, 0n, 0n, 0n], [0n]}, [10n, 1n, 6n, 2n, 6n], 26n, True{}, True{}, 2n}

# LAW 34. Full-state end-to-end epoch lifecycle story exercising:
#   - Delegate, re-Delegate, Undelegate + per-epoch delegation snapshots (H1.2)
#   - UpdatePillar >100 refusal + EpochRewardTermsSpork split protection (M3.2)
#   - Revoke + revoked-pillar delegation refusal + post-revocation zeroing
#   - No-op SettlePillar when due==0 + spork-capped multi-epoch settlement (H1.1)
#   - Wired Sentinel >90% vs exact 90% uptime inside SettleSentinel (M3.1)
#   - Per-contract isolated Collect{Pillar/Sentinel/Stake, acc} + double-claim refusal (H1.3)
law epoch_lifecycle_story:
  {R.run([R.Delegate{1n, 0n}, R.Delegate{2n, 1n}, R.Delegate{2n, 0n}, R.UpdatePillar{0n, 0n, 101n, 50n}, R.UpdatePillar{0n, 0n, 50n, 100n}, R.Revoke{1n, 3n}, R.Delegate{5n, 1n}, R.SettlePillar{4n, 4n}, R.AdvanceEpoch{}, R.Undelegate{1n}, R.AdvanceEpoch{}, R.AdvanceEpoch{}, R.SettlePillar{4n, 4n}, R.SettleSentinel{3n}, R.SettleStake{2n}, R.Collect{R.Pillar{}, 0n}, R.Collect{R.Pillar{}, 0n}, R.Collect{R.Stake{}, 0n}, R.Collect{R.Sentinel{}, 5n}, R.Collect{R.Sentinel{}, 4n}, R.Collect{R.Pillar{}, 1n}, R.Collect{R.Pillar{}, 2n}, R.Collect{R.Pillar{}, 3n}, R.Undelegate{1n}], story_start()) == story_expected() : R.State}
