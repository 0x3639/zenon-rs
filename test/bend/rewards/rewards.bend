import Base
import ../ledger/ledger.bend as L

# A model of Zenon's epoch reward distribution, delegation accounting, entity
# eligibility/revocation, epoch snapshots, EpochRewardTermsSpork, per-contract
# deposits, and reward claims (vm/embedded/implementation/pillars.go,
# sentinel.go, stake.go, common.go, consensus/api.go, consensus/points.go).
#
#   node                                          model
#   ----                                          -----
#   pillars.DelegateMethod                        Delegate
#   pillars.UndelegateMethod                      Undelegate
#   pillars.UpdatePillarMethod                    UpdatePillar
#   pillars/sentinel/stake.RevokeMethod           Revoke
#   epoch ticker advance                          AdvanceEpoch
#   pillars.UpdateEmbeddedPillarMethod            SettlePillar
#   sentinel.UpdateEmbeddedSentinelMethod         SettleSentinel
#   stake.UpdateEmbeddedStakeMethod               SettleStake
#   common.CollectRewardMethod (per contract)     Collect{role, account}
#
# Key parity details matched against go-zenon/dev:
#   - Delegate(pillar) takes no amount, does not lock/debit account ZNN,
#     requires an active pillar, and overwrites any prior delegation of the
#     backer (pillars.go:924-992).
#   - Undelegate() removes the backer's DelegationInfo or refuses if absent
#     (pillars.go:1024-1040).
#   - AdvanceEpoch snapshots (cur_epoch, dels, znn) into snaps before closing
#     the epoch (H1.2: consensus/api.go:101-129, pillars.go:579); SettlePillar
#     for epoch ep reads the epoch-ep snapshot rather than live delegations.
#   - Pillar split uses both GiveBlockRewardPercentage and
#     GiveDelegateRewardPercentage (pillars.go:553-571) and rejects >100 at
#     validation (checkPillarPercentages, pillars.go:54-62). Under
#     EpochRewardTermsSpork (M3.2: pillars.go:445-495, 757-804, 902-919),
#     UpdatePillar records baseline terms at epoch 0 (if absent) and schedules
#     the new percentages at effectiveEpoch = cur_epoch + 1 so unsettled
#     earlier epochs keep the prior split.
#   - Pillar DelegationReward includes the produced/expected momentum factor
#     (M3.3: pillars.go:659, 675-683): 0 when expected == 0, else
#     floor(floor(del_budget * produced * weight / expected) / total_weight).
#   - Sentinel strict >90% uptime (M3.1: sentinel.go:254) is wired directly
#     into Entity.pool_weight(Sentinel{}, ...) inside SettleSentinel.
#   - Revoke records rev_ep = Some{cur_epoch}: entities revoked during an epoch
#     may still earn for ep <= rev_ep if eligible (pillars.go:509,
#     sentinel.go:247-256, stake.go:238-248), while ep > rev_ep earns 0.
#   - SettlePillar / SettleSentinel / SettleStake each maintain an independent
#     epoch ratchet and loop over all due epochs (due = cur_epoch - contract_ep),
#     capped at max_ep_per_call when spork_dp == True (DynamicPlasmaSpork,
#     MaxRewardEpochsPerCall = 50 on-chain) and unbounded pre-spork; when
#     due == 0 they succeed as a no-op (H1.1: pillars.go:713-724,
#     sentinel.go:323-334).
#   - RewardDeposit is keyed per embedded contract (H1.3: Pillar, Sentinel,
#     Stake stored separately in Deposits); Collect{role, account} drains the
#     caller's full deposit for that contract only and refuses when zero
#     (common.go:168-215).

type Role is Data:
  Pillar{}
  Sentinel{}
  Stake{}

# One reward-earning entity: pillar, sentinel, or stake position.
#   weight       Pillar produced momentums / Sentinel weight / Stake weight
#   expected     Pillar expected momentums (must satisfy weight <= expected; 0 -> 0 reward)
#   active_secs  Sentinel active seconds in epoch (wired into Sentinel.uptime_ok)
#   epoch_dur    Sentinel epoch duration in seconds (wired into Sentinel.uptime_ok)
#   give_block   Pillar GiveBlockRewardPercentage (in [0, 100])
#   give_del     Pillar GiveDelegateRewardPercentage (in [0, 100])
type Entity is Data:
  Entity{id: Nat, role: Role, owner: Nat, active: Bool, rev_ep: Maybe<&2, Nat>, eligible: Bool, weight: Nat, expected: Nat, active_secs: Nat, epoch_dur: Nat, give_block: Nat, give_del: Nat}

# One active delegation pointer from backer to pillar (weight = znn[backer]).
type Delegation is Data:
  Delegation{backer: Nat, pillar: Nat}

# Per-epoch snapshot of delegations and ZNN balances captured when an epoch closes.
type EpochSnap is Data:
  EpochSnap{epoch: Nat, dels: +List<Delegation>, znn: +List<Nat>}

# One scheduled PillarEpochTerms record (EpochRewardTermsSpork).
type TermsEntry is Data:
  TermsEntry{pillar: Nat, eff_epoch: Nat, give_block: Nat, give_del: Nat}

# Resolved Pillar reward split percentages.
type SplitPct is Data:
  SplitPct{give_block: Nat, give_del: Nat}

# Accumulator for scanning governing PillarEpochTerms.
type TermsBest is Data:
  NoBest{}
  Best{eff: Nat, split: SplitPct}

# Per-contract accumulated unclaimed RewardDeposit tables (common.go:123-215).
type Deposits is Data:
  Deposits{pillar_deps: +List<Nat>, sentinel_deps: +List<Nat>, stake_deps: +List<Nat>}

# Result of settling a batch of due epochs in one UpdateEmbedded* call.
type LoopOut is Data:
  LoopOut{ep: Nat, deps: +List<Nat>, budget_total: Nat}

# Operations on the rewards and delegation state.
type Action is Data:
  Delegate{backer: Nat, pillar: Nat}
  Undelegate{backer: Nat}
  UpdatePillar{id: Nat, caller: Nat, give_block: Nat, give_del: Nat}
  Revoke{id: Nat, caller: Nat}
  AdvanceEpoch{}
  SettlePillar{block_budget: Nat, del_budget: Nat}
  SettleSentinel{budget: Nat}
  SettleStake{budget: Nat}
  Collect{role: Role, account: Nat}

# Full rewards & delegation state.
type State is Data:
  State{znn: +List<Nat>, dels: +List<Delegation>, snaps: +List<EpochSnap>, entities: +List<Entity>, terms: +List<TermsEntry>, cur_epoch: Nat, pillar_ep: Nat, sentinel_ep: Nat, stake_ep: Nat, deposits: Deposits, payouts: +List<Nat>, budget_total: Nat, spork_dp: Bool, spork_terms: Bool, max_ep_per_call: Nat}

# Result of applying an action.
type Out is Data:
  Refused{}
  Accepted{state: State}

# Result of removing a backer's delegation.
type Undel is Data:
  NoDel{}
  Undone{pillar: Nat, dels: +List<Delegation>}

# Result of revoking an entity.
type EntOut is Data:
  NoEnt{}
  UpdatedEnt{entities: +List<Entity>}

# Result of updating a Pillar's percentages (carrying old percentages for terms baseline).
type UpdPillarOut is Data:
  NoPillarUpd{}
  PillarUpd{old_gb: Nat, old_gd: Nat, entities: +List<Entity>}

# Result of draining an account's per-contract RewardDeposit.
type Claimed is Data:
  NoReward{}
  Paid{amount: Nat, deps: +List<Nat>}

# Role equality, Deposits helpers, uptime, and entity eligibility
# ---------------------------------------------------------------

def Role.is_eq(+a: Role, +b: Role) -> Bool:
  match a b:
    case Pillar{} Pillar{}:
      True{}
    case Sentinel{} Sentinel{}:
      True{}
    case Stake{} Stake{}:
      True{}
    case _ _:
      False{}

def Deposits.get(+r: Role, +ds: Deposits) -> +List<Nat>:
  match r ds:
    case Pillar{} Deposits{p, s, st}:
      p
    case Sentinel{} Deposits{p, s, st}:
      s
    case Stake{} Deposits{p, s, st}:
      st

def Deposits.set(+r: Role, +ds: Deposits, +xs: +List<Nat>) -> Deposits:
  match r ds:
    case Pillar{} Deposits{p, s, st}:
      Deposits{xs, s, st}
    case Sentinel{} Deposits{p, s, st}:
      Deposits{p, xs, st}
    case Stake{} Deposits{p, s, st}:
      Deposits{p, s, xs}

def Deposits.sum(+ds: Deposits) -> Nat:
  match ds:
    case Deposits{p, s, st}:
      Nat.add(L.Bal.sum(p), Nat.add(L.Bal.sum(s), L.Bal.sum(st)))

# Sentinel uptime predicate (sentinel.go:254): strictly > 90% of epochDuration.
# Exact 90% returns False.
def Sentinel.uptime_ok(+active_secs: Nat, +epoch_dur: Nat) -> Bool:
  Nat.is_lt(Nat.mul(epoch_dur, 90n), Nat.mul(active_secs, 100n))

# Role-specific eligibility wired directly into pool settlement (M3.1).
def Entity.role_eligible(+k: Role, +active_secs: Nat, +epoch_dur: Nat) -> Bool:
  match k:
    case Sentinel{}:
      Sentinel.uptime_ok(active_secs, epoch_dur)
    case _:
      True{}

# Active-in-epoch check:
#   - active == True                 -> True
#   - active == False, rev_ep None   -> False (revoked prior to epoch 0)
#   - active == False, rev_ep Some r -> ep <= r (zero for all epochs ep > r)
def Entity.active_in_epoch(+active: Bool, +rev_ep: Maybe<&2, Nat>, +ep: Nat) -> Bool:
  match active rev_ep:
    case True{} _:
      True{}
    case False{} None{}:
      False{}
    case False{} Some{re}:
      Nat.is_le(ep, re)

# Effective entity-level eligibility for epoch ep.
def Entity.is_eligible(+e: Entity, +ep: Nat) -> Bool:
  match e:
    case Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}:
      Bool.and(Entity.active_in_epoch(active, rev_ep, ep), eligible)

# Valid Pillar percentage check (pillars.go:54-62): give_block <= 100 && give_del <= 100.
def Entity.valid_pct(+e: Entity) -> Bool:
  match e:
    case Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}:
      Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))

def Entities.valid_pcts(+es: +List<Entity>) -> Bool:
  match es:
    case Nil{}:
      True{}
    case Con{e, t}:
      Bool.and(Entity.valid_pct(e), Entities.valid_pcts(t))

# Valid Pillar production invariant: produced (weight) <= expected.
def Entity.valid_prod(+e: Entity) -> Bool:
  match e:
    case Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}:
      Bool.pick(Bool, Role.is_eq(role, Pillar{}), Nat.is_le(weight, expected), True{})

def Entities.valid_prod(+es: +List<Entity>) -> Bool:
  match es:
    case Nil{}:
      True{}
    case Con{e, t}:
      Bool.and(Entity.valid_prod(e), Entities.valid_prod(t))

# Valid scheduled reward terms percentages (every entry <= 100).
def Terms.valid_entry(+te: TermsEntry) -> Bool:
  match te:
    case TermsEntry{p, eff, gb, gd}:
      Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))

def Terms.valid_pcts(+ts: +List<TermsEntry>) -> Bool:
  match ts:
    case Nil{}:
      True{}
    case Con{te, t}:
      Bool.and(Terms.valid_entry(te), Terms.valid_pcts(t))

# Check whether an active Pillar with id == want exists.
def Entities.is_active_pillar(+es: +List<Entity>, +want: Nat) -> Bool:
  match es:
    case Nil{}:
      False{}
    case Con{Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, t}:
      Bool.pick(Bool, Nat.is_eq(id, want), Bool.and(Role.is_eq(role, Pillar{}), active), Entities.is_active_pillar(t, want))

# Per-epoch delegation snapshots (H1.2)
# -------------------------------------

def Snaps.pick(+hit: Bool, +here: EpochSnap, +rest: EpochSnap) -> EpochSnap:
  match hit:
    case True{}:
      here
    case False{}:
      rest

def Snaps.get(+want: Nat, +ss: +List<EpochSnap>, +fb_dels: +List<Delegation>, +fb_znn: +List<Nat>) -> EpochSnap:
  match ss:
    case Nil{}:
      EpochSnap{want, fb_dels, fb_znn}
    case Con{EpochSnap{ep, ds, zs}, t}:
      Snaps.pick(Nat.is_eq(ep, want), EpochSnap{ep, ds, zs}, Snaps.get(want, t, fb_dels, fb_znn))

# EpochRewardTermsSpork scheduling and resolution (M3.2)
# ------------------------------------------------------

def Terms.has_pillar(+ts: +List<TermsEntry>, +want: Nat) -> Bool:
  match ts:
    case Nil{}:
      False{}
    case Con{TermsEntry{p, eff, gb, gd}, t}:
      Bool.or(Nat.is_eq(p, want), Terms.has_pillar(t, want))

def Terms.upsert.go(+hit: Bool, +h: TermsEntry, +ne: TermsEntry, +t: +List<TermsEntry>, +rest: +List<TermsEntry>) -> +List<TermsEntry>:
  match hit:
    case True{}:
      Con{ne, t}
    case False{}:
      Con{h, rest}

def Terms.upsert(+ts: +List<TermsEntry>, +want: Nat, +eff: Nat, +gb: Nat, +gd: Nat) -> +List<TermsEntry>:
  match ts:
    case Nil{}:
      [TermsEntry{want, eff, gb, gd}]
    case Con{TermsEntry{p, e, g1, g2}, t}:
      Terms.upsert.go(Bool.and(Nat.is_eq(p, want), Nat.is_eq(e, eff)), TermsEntry{p, e, g1, g2}, TermsEntry{want, eff, gb, gd}, t, Terms.upsert(t, want, eff, gb, gd))

def Terms.ensure_baseline(+has: Bool, +ts: +List<TermsEntry>, +id: Nat, +old_gb: Nat, +old_gd: Nat) -> +List<TermsEntry>:
  match has:
    case True{}:
      ts
    case False{}:
      Con{TermsEntry{id, 0n, old_gb, old_gd}, ts}

def Terms.schedule.go(+do_sched: Bool, +ts: +List<TermsEntry>, +id: Nat, +ce: Nat, +old_gb: Nat, +old_gd: Nat, +new_gb: Nat, +new_gd: Nat) -> +List<TermsEntry>:
  match do_sched:
    case False{}:
      ts
    case True{}:
      +ts1 = Terms.ensure_baseline(Terms.has_pillar(ts, id), ts, id, old_gb, old_gd)
      Terms.upsert(ts1, id, 1n+ce, new_gb, new_gd)

def Terms.schedule(+spork_terms: Bool, +ts: +List<TermsEntry>, +id: Nat, +ce: Nat, +old_gb: Nat, +old_gd: Nat, +new_gb: Nat, +new_gd: Nat) -> +List<TermsEntry>:
  +changed = Bool.not(Bool.and(Nat.is_eq(new_gb, old_gb), Nat.is_eq(new_gd, old_gd)))
  Terms.schedule.go(Bool.and(spork_terms, changed), ts, id, ce, old_gb, old_gd, new_gb, new_gd)

def Terms.pick_best(+take: Bool, +cand: TermsBest, +cur: TermsBest) -> TermsBest:
  match take:
    case True{}:
      cand
    case False{}:
      cur

def Terms.better(+eff: Nat, +cur: TermsBest) -> Bool:
  match cur:
    case NoBest{}:
      True{}
    case Best{be, sp}:
      Nat.is_ge(eff, be)

def Terms.scan(+ts: +List<TermsEntry>, +want: Nat, +ep: Nat, +acc: TermsBest) -> TermsBest:
  match ts:
    case Nil{}:
      acc
    case Con{TermsEntry{p, eff, gb, gd}, t}:
      +elig = Bool.and(Nat.is_eq(p, want), Nat.is_le(eff, ep))
      +acc1 = Terms.pick_best(Bool.and(elig, Terms.better(eff, acc)), Best{eff, SplitPct{gb, gd}}, acc)
      Terms.scan(t, want, ep, acc1)

def Terms.unwrap(+b: TermsBest, +live_gb: Nat, +live_gd: Nat) -> SplitPct:
  match b:
    case NoBest{}:
      SplitPct{live_gb, live_gd}
    case Best{eff, sp}:
      sp

def Terms.resolve(+spork_terms: Bool, +ts: +List<TermsEntry>, +want: Nat, +ep: Nat, +live_gb: Nat, +live_gd: Nat) -> SplitPct:
  match spork_terms:
    case False{}:
      SplitPct{live_gb, live_gd}
    case True{}:
      Terms.unwrap(Terms.scan(ts, want, ep, NoBest{}), live_gb, live_gd)

# Delegations (pillars.go:924-1040)
# ---------------------------------

def Dels.has_backer(+b: Nat, +ds: +List<Delegation>) -> Bool:
  match ds:
    case Nil{}:
      False{}
    case Con{Delegation{backer, pillar}, t}:
      Bool.or(Nat.is_eq(backer, b), Dels.has_backer(b, t))

def Dels.unique_backers(+ds: +List<Delegation>) -> Bool:
  match ds:
    case Nil{}:
      True{}
    case Con{Delegation{backer, pillar}, t}:
      Bool.and(Bool.not(Dels.has_backer(backer, t)), Dels.unique_backers(t))

def Dels.pillar_of.go(+hit: Bool, +p: Nat, +rest: Maybe<&2, Nat>) -> Maybe<&2, Nat>:
  match hit:
    case True{}:
      Some{p}
    case False{}:
      rest

def Dels.pillar_of(+b: Nat, +ds: +List<Delegation>) -> Maybe<&2, Nat>:
  match ds:
    case Nil{}:
      None{}
    case Con{Delegation{backer, pillar}, t}:
      Dels.pillar_of.go(Nat.is_eq(backer, b), pillar, Dels.pillar_of(b, t))

def Dels.set.go(+hit: Bool, +b: Nat, +p: Nat, +new_p: Nat, +t: +List<Delegation>, +rest: +List<Delegation>) -> +List<Delegation>:
  match hit:
    case True{}:
      Con{Delegation{b, new_p}, t}
    case False{}:
      Con{Delegation{b, p}, rest}

# Point backer want at new_p, replacing any earlier delegation in place.
def Dels.set(+ds: +List<Delegation>, +want: Nat, +new_p: Nat) -> +List<Delegation>:
  match ds:
    case Nil{}:
      [Delegation{want, new_p}]
    case Con{Delegation{b, p}, t}:
      Dels.set.go(Nat.is_eq(b, want), b, p, new_p, t, Dels.set(t, want, new_p))

# Dynamic ZNN weight delegated to a specific pillar p.
def Dels.pillar_weight(+p: Nat, +ds: +List<Delegation>, +znn: +List<Nat>) -> Nat:
  match ds:
    case Nil{}:
      0n
    case Con{Delegation{backer, pillar}, t}:
      Bool.pick(Nat, Nat.is_eq(pillar, p), Nat.add(L.Bal.get(backer, znn), Dels.pillar_weight(p, t, znn)), Dels.pillar_weight(p, t, znn))

# Total ZNN weight across all active delegations.
def Dels.total_weight(+ds: +List<Delegation>, +znn: +List<Nat>) -> Nat:
  match ds:
    case Nil{}:
      0n
    case Con{Delegation{backer, pillar}, t}:
      Nat.add(L.Bal.get(backer, znn), Dels.total_weight(t, znn))

def Dels.pick(+hit: Bool, +here: Undel, +rest: Undel) -> Undel:
  match hit:
    case True{}:
      here
    case False{}:
      rest

def Dels.skip(+d: Delegation, +u: Undel) -> Undel:
  match u:
    case NoDel{}:
      NoDel{}
    case Undone{pillar, ds}:
      Undone{pillar, Con{d, ds}}

def Dels.remove(+ds: +List<Delegation>, +want: Nat) -> Undel:
  match ds:
    case Nil{}:
      NoDel{}
    case Con{Delegation{backer, pillar}, t}:
      Dels.pick(Nat.is_eq(backer, want), Undone{pillar, t}, Dels.skip(Delegation{backer, pillar}, Dels.remove(t, want)))

# Entity updates and revocation
# -----------------------------

def Ent.pick(+hit: Bool, +here: EntOut, +rest: EntOut) -> EntOut:
  match hit:
    case True{}:
      here
    case False{}:
      rest

def Ent.skip(+e: Entity, +r: EntOut) -> EntOut:
  match r:
    case NoEnt{}:
      NoEnt{}
    case UpdatedEnt{es}:
      UpdatedEnt{Con{e, es}}

def Ent.here(+ok: Bool, +e: Entity, +t: +List<Entity>) -> EntOut:
  match ok:
    case False{}:
      NoEnt{}
    case True{}:
      UpdatedEnt{Con{e, t}}

def UpdPillar.pick(+hit: Bool, +here: UpdPillarOut, +rest: UpdPillarOut) -> UpdPillarOut:
  match hit:
    case True{}:
      here
    case False{}:
      rest

def UpdPillar.skip(+e: Entity, +r: UpdPillarOut) -> UpdPillarOut:
  match r:
    case NoPillarUpd{}:
      NoPillarUpd{}
    case PillarUpd{ogb, ogd, es}:
      PillarUpd{ogb, ogd, Con{e, es}}

def UpdPillar.here(+ok: Bool, +ogb: Nat, +ogd: Nat, +e: Entity, +t: +List<Entity>) -> UpdPillarOut:
  match ok:
    case False{}:
      NoPillarUpd{}
    case True{}:
      PillarUpd{ogb, ogd, Con{e, t}}

# Update a Pillar's give_block / give_del percentages (only owner, active Pillar, <= 100).
def Entities.update_pillar(+es: +List<Entity>, +want: Nat, +caller: Nat, +new_gb: Nat, +new_gd: Nat) -> UpdPillarOut:
  match es:
    case Nil{}:
      NoPillarUpd{}
    case Con{Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, t}:
      +ok = Bool.and(Role.is_eq(role, Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(new_gb, 100n), Nat.is_le(new_gd, 100n)))))
      UpdPillar.pick(Nat.is_eq(id, want), UpdPillar.here(ok, gb, gd, Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, new_gb, new_gd}, t), UpdPillar.skip(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, Entities.update_pillar(t, want, caller, new_gb, new_gd)))

# Revoke entity want at cur_epoch: only its owner can revoke, and only while active.
def Entities.revoke(+es: +List<Entity>, +want: Nat, +caller: Nat, +cur_epoch: Nat) -> EntOut:
  match es:
    case Nil{}:
      NoEnt{}
    case Con{Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, t}:
      +ok = Bool.and(Nat.is_eq(caller, owner), active)
      Ent.pick(Nat.is_eq(id, want), Ent.here(ok, Entity{id, role, owner, False{}, Some{cur_epoch}, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, t), Ent.skip(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, Entities.revoke(t, want, caller, cur_epoch)))

# Epoch weight and reward calculation
# -----------------------------------

# Effective block-production weight for a Pillar in epoch ep (0 if other role,
# ineligible, or expected == 0 per pillars.go:659).
def Entity.pillar_block_weight(+e: Entity, +ep: Nat) -> Nat:
  match e:
    case Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}:
      Bool.pick(Nat, Bool.and(Role.is_eq(role, Pillar{}), Bool.and(Entity.is_eligible(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, ep), Nat.is_gt(expected, 0n))), weight, 0n)

# Effective delegation weight for a Pillar in epoch ep.
def Entity.pillar_del_weight(+e: Entity, +ds: +List<Delegation>, +znn: +List<Nat>, +ep: Nat) -> Nat:
  match e:
    case Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}:
      Bool.pick(Nat, Bool.and(Role.is_eq(role, Pillar{}), Entity.is_eligible(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, ep)), Dels.pillar_weight(id, ds, znn), 0n)

# Effective weight for a Sentinel or Stake entity in epoch ep.
# Sentinel enforces Sentinel.uptime_ok(active_secs, epoch_dur) directly (M3.1).
def Entity.pool_weight(+k: Role, +e: Entity, +ep: Nat) -> Nat:
  match e:
    case Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}:
      Bool.pick(Nat, Bool.and(Role.is_eq(k, role), Bool.and(Entity.is_eligible(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, ep), Entity.role_eligible(k, active_secs, epoch_dur))), weight, 0n)

def Entities.total_block_weight(+es: +List<Entity>, +ep: Nat) -> Nat:
  match es:
    case Nil{}:
      0n
    case Con{e, t}:
      Nat.add(Entity.pillar_block_weight(e, ep), Entities.total_block_weight(t, ep))

def Entities.total_del_weight(+es: +List<Entity>, +ds: +List<Delegation>, +znn: +List<Nat>, +ep: Nat) -> Nat:
  match es:
    case Nil{}:
      0n
    case Con{e, t}:
      Nat.add(Entity.pillar_del_weight(e, ds, znn, ep), Entities.total_del_weight(t, ds, znn, ep))

def Entities.total_pool_weight(+k: Role, +es: +List<Entity>, +ep: Nat) -> Nat:
  match es:
    case Nil{}:
      0n
    case Con{e, t}:
      Nat.add(Entity.pool_weight(k, e, ep), Entities.total_pool_weight(k, t, ep))

# Proportional share floor(budget * w / total_w), returning 0 when total_w == 0.
def Share.prop(+budget: Nat, +w: Nat, +total_w: Nat) -> Nat:
  match total_w:
    case 0n:
      0n
    case 1n+wp:
      Nat.div(Nat.mul(budget, w), 1n+wp)

# Pillar delegation share with produced/expected momentum factor (M3.3,
# pillars.go:659, 675-683):
#   0 if expected == 0 or total_w == 0,
#   else floor(floor(budget * produced * w / expected) / total_w).
def Share.prop_scaled.go(+budget: Nat, +produced: Nat, +ep: Nat, +w: Nat, +total_w: Nat) -> Nat:
  match total_w:
    case 0n:
      0n
    case 1n+wp:
      Nat.div(Nat.div(Nat.mul(Nat.mul(budget, produced), w), 1n+ep), 1n+wp)

def Share.prop_scaled(+budget: Nat, +produced: Nat, +expected: Nat, +w: Nat, +total_w: Nat) -> Nat:
  match expected:
    case 0n:
      0n
    case 1n+ep:
      Share.prop_scaled.go(budget, produced, ep, w, total_w)

def Entity.pillar_block_reward(+e: Entity, +ep: Nat, +block_budget: Nat, +total_bw: Nat) -> Nat:
  Share.prop(block_budget, Entity.pillar_block_weight(e, ep), total_bw)

def Entity.pillar_del_reward(+e: Entity, +ds: +List<Delegation>, +znn: +List<Nat>, +ep: Nat, +del_budget: Nat, +total_dw: Nat) -> Nat:
  match e:
    case Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}:
      +w = Entity.pillar_del_weight(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, ds, znn, ep)
      Share.prop_scaled(del_budget, weight, expected, w, total_dw)

def Entity.pool_reward(+k: Role, +e: Entity, +ep: Nat, +budget: Nat, +total_w: Nat) -> Nat:
  Share.prop(budget, Entity.pool_weight(k, e, ep), total_w)

# Exact two-pool Pillar split (pillars.go:554-569):
#   to_backers = floor((give_block * block_r + give_del * del_r) / 100)
#   to_owner   = (block_r + del_r) - to_backers
def Pillar.backer_share(+block_r: Nat, +del_r: Nat, +give_block: Nat, +give_del: Nat) -> Nat:
  Nat.div(Nat.add(Nat.mul(give_block, block_r), Nat.mul(give_del, del_r)), 100n)

def Pillar.owner_share(+block_r: Nat, +del_r: Nat, +give_block: Nat, +give_del: Nat) -> Nat:
  Nat.sub(Nat.add(block_r, del_r), Pillar.backer_share(block_r, del_r, give_block, give_del))

# Reward crediting into per-contract RewardDeposit (common.go:123-136)
# --------------------------------------------------------------------

def Rewards.credit(+account: Nat, +amount: Nat, +deps: +List<Nat>) -> +List<Nat>:
  match amount:
    case 0n:
      deps
    case 1n+ap:
      L.Bal.credit(account, deps, 1n+ap)

# Distribute a pillar's backer share proportionally across backers of pillar id.
def Rewards.credit_backers(+pillar: Nat, +to_backers: Nat, +total_del: Nat, +ds: +List<Delegation>, +znn: +List<Nat>, +deps: +List<Nat>) -> +List<Nat>:
  match ds:
    case Nil{}:
      deps
    case Con{Delegation{backer, p}, t}:
      +rest = Rewards.credit_backers(pillar, to_backers, total_del, t, znn, deps)
      +share = Bool.pick(Nat, Nat.is_eq(p, pillar), Nat.div(Nat.mul(to_backers, L.Bal.get(backer, znn)), total_del), 0n)
      Rewards.credit(backer, share, rest)

def Rewards.credit_pillar.go(+total_del: Nat, +id: Nat, +owner: Nat, +block_r: Nat, +del_r: Nat, +sp: SplitPct, +ds: +List<Delegation>, +znn: +List<Nat>, +deps: +List<Nat>) -> +List<Nat>:
  match total_del sp:
    case 0n SplitPct{gb, gd}:
      +to_b = Pillar.backer_share(block_r, del_r, gb, gd)
      +to_o = Pillar.owner_share(block_r, del_r, gb, gd)
      Rewards.credit(owner, Nat.add(to_o, to_b), deps)
    case 1n+dp SplitPct{gb, gd}:
      +to_b = Pillar.backer_share(block_r, del_r, gb, gd)
      +to_o = Pillar.owner_share(block_r, del_r, gb, gd)
      Rewards.credit(owner, to_o, Rewards.credit_backers(id, to_b, 1n+dp, ds, znn, deps))

# Distribute one Pillar's two-pool reward between owner and backers.
# If no delegators (total_del == 0), both to_o and to_b go to owner (pillars.go:593-604).
def Rewards.credit_pillar(+id: Nat, +owner: Nat, +block_r: Nat, +del_r: Nat, +sp: SplitPct, +ds: +List<Delegation>, +znn: +List<Nat>, +deps: +List<Nat>) -> +List<Nat>:
  Rewards.credit_pillar.go(Dels.pillar_weight(id, ds, znn), id, owner, block_r, del_r, sp, ds, znn, deps)

def Rewards.settle_pillars(+ep: Nat, +es: +List<Entity>, +block_budget: Nat, +total_bw: Nat, +del_budget: Nat, +total_dw: Nat, +ds: +List<Delegation>, +znn: +List<Nat>, +spork_terms: Bool, +terms: +List<TermsEntry>, +deps: +List<Nat>) -> +List<Nat>:
  match es:
    case Nil{}:
      deps
    case Con{Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, t}:
      +e = {Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd} : Entity}
      +rest = Rewards.settle_pillars(ep, t, block_budget, total_bw, del_budget, total_dw, ds, znn, spork_terms, terms, deps)
      +br = Entity.pillar_block_reward(e, ep, block_budget, total_bw)
      +dr = Entity.pillar_del_reward(e, ds, znn, ep, del_budget, total_dw)
      +sp = Terms.resolve(spork_terms, terms, id, ep, gb, gd)
      Rewards.credit_pillar(id, owner, br, dr, sp, ds, znn, rest)

def Rewards.settle_pillar_snap(+ep: Nat, +es: +List<Entity>, +snap: EpochSnap, +spork_terms: Bool, +terms: +List<TermsEntry>, +bb: Nat, +db: Nat, +pdeps: +List<Nat>) -> +List<Nat>:
  match snap:
    case EpochSnap{sep, ds, zs}:
      +tbw = Entities.total_block_weight(es, ep)
      +tdw = Entities.total_del_weight(es, ds, zs, ep)
      Rewards.settle_pillars(ep, es, bb, tbw, db, tdw, ds, zs, spork_terms, terms, pdeps)

def Rewards.settle_pool(+k: Role, +ep: Nat, +es: +List<Entity>, +budget: Nat, +total_w: Nat, +deps: +List<Nat>) -> +List<Nat>:
  match es:
    case Nil{}:
      deps
    case Con{Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, t}:
      +e = {Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd} : Entity}
      +rest = Rewards.settle_pool(k, ep, t, budget, total_w, deps)
      +r = Entity.pool_reward(k, e, ep, budget, total_w)
      Rewards.credit(owner, r, rest)

# Multi-epoch settlement loops (H1.1: pillars.go:713-736, sentinel.go:323-339)
# ----------------------------------------------------------------------------

def Settle.count(+spork_dp: Bool, +max_ep: Nat, +ep: Nat, +ce: Nat) -> Nat:
  +due = Nat.sub(ce, ep)
  Bool.pick(Nat, spork_dp, Nat.min(due, max_ep), due)

def Settle.pillar_loop(+n: Nat, +ep: Nat, +es: +List<Entity>, +snaps: +List<EpochSnap>, +fb_dels: +List<Delegation>, +fb_znn: +List<Nat>, +spork_terms: Bool, +terms: +List<TermsEntry>, +bb: Nat, +db: Nat, +pdeps: +List<Nat>, +bt: Nat) -> LoopOut:
  match n:
    case 0n:
      LoopOut{ep, pdeps, bt}
    case 1n+np:
      +snap = Snaps.get(ep, snaps, fb_dels, fb_znn)
      +pdeps1 = Rewards.settle_pillar_snap(ep, es, snap, spork_terms, terms, bb, db, pdeps)
      Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, spork_terms, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db)))

def Settle.pool_loop(+k: Role, +n: Nat, +ep: Nat, +es: +List<Entity>, +budget: Nat, +rdeps: +List<Nat>, +bt: Nat) -> LoopOut:
  match n:
    case 0n:
      LoopOut{ep, rdeps, bt}
    case 1n+np:
      +tw = Entities.total_pool_weight(k, es, ep)
      +rdeps1 = Rewards.settle_pool(k, ep, es, budget, tw, rdeps)
      Settle.pool_loop(k, np, 1n+ep, es, budget, rdeps1, Nat.add(bt, budget))

# Draining accumulated per-contract RewardDeposit on CollectReward (common.go:168-215)
# ------------------------------------------------------------------------------------

def Bal.drain.here(+v: Nat, +t: +List<Nat>) -> Claimed:
  match v:
    case 0n:
      NoReward{}
    case 1n+vp:
      Paid{1n+vp, Con{0n, t}}

def Bal.drain.skip(+h: Nat, +c: Claimed) -> Claimed:
  match c:
    case NoReward{}:
      NoReward{}
    case Paid{amt, ds}:
      Paid{amt, Con{h, ds}}

# Withdraw the full accumulated RewardDeposit for acc, zeroing it in place.
# Returns NoReward if acc has 0 deposit.
def Bal.drain(+acc: Nat, +deps: +List<Nat>) -> Claimed:
  match acc deps:
    case _ Nil{}:
      NoReward{}
    case 0n Con{h, t}:
      Bal.drain.here(h, t)
    case 1n+ap Con{h, t}:
      Bal.drain.skip(h, Bal.drain(ap, t))

# State transitions
# -----------------

def Step.delegate(+ok: Bool, +znn: +List<Nat>, +dels: +List<Delegation>, +snaps: +List<EpochSnap>, +es: +List<Entity>, +terms: +List<TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat) -> Out:
  match ok:
    case False{}:
      Refused{}
    case True{}:
      Accepted{State{znn, Dels.set(dels, backer, pillar), snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}}

def Step.undelegate(+u: Undel, +znn: +List<Nat>, +snaps: +List<EpochSnap>, +es: +List<Entity>, +terms: +List<TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> Out:
  match u:
    case NoDel{}:
      Refused{}
    case Undone{pillar, dels}:
      Accepted{State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}}

def Step.update_pillar(+r: UpdPillarOut, +id: Nat, +new_gb: Nat, +new_gd: Nat, +znn: +List<Nat>, +dels: +List<Delegation>, +snaps: +List<EpochSnap>, +terms: +List<TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> Out:
  match r:
    case NoPillarUpd{}:
      Refused{}
    case PillarUpd{old_gb, old_gd, es}:
      +terms1 = Terms.schedule(st, terms, id, ce, old_gb, old_gd, new_gb, new_gd)
      Accepted{State{znn, dels, snaps, es, terms1, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}}

def Step.ent(+r: EntOut, +znn: +List<Nat>, +dels: +List<Delegation>, +snaps: +List<EpochSnap>, +terms: +List<TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> Out:
  match r:
    case NoEnt{}:
      Refused{}
    case UpdatedEnt{es}:
      Accepted{State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}}

def Step.settle_pillar(+res: LoopOut, +znn: +List<Nat>, +dels: +List<Delegation>, +snaps: +List<EpochSnap>, +es: +List<Entity>, +terms: +List<TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> Out:
  match res:
    case LoopOut{pe1, pdeps1, bt1}:
      Accepted{State{znn, dels, snaps, es, terms, ce, pe1, se, ste, Deposits.set(Pillar{}, deps, pdeps1), pay, bt1, sdp, st, mep}}

def Step.settle_sentinel(+res: LoopOut, +znn: +List<Nat>, +dels: +List<Delegation>, +snaps: +List<EpochSnap>, +es: +List<Entity>, +terms: +List<TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> Out:
  match res:
    case LoopOut{se1, sdeps1, bt1}:
      Accepted{State{znn, dels, snaps, es, terms, ce, pe, se1, ste, Deposits.set(Sentinel{}, deps, sdeps1), pay, bt1, sdp, st, mep}}

def Step.settle_stake(+res: LoopOut, +znn: +List<Nat>, +dels: +List<Delegation>, +snaps: +List<EpochSnap>, +es: +List<Entity>, +terms: +List<TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> Out:
  match res:
    case LoopOut{ste1, stdeps1, bt1}:
      Accepted{State{znn, dels, snaps, es, terms, ce, pe, se, ste1, Deposits.set(Stake{}, deps, stdeps1), pay, bt1, sdp, st, mep}}

def Step.collect(+c: Claimed, +role: Role, +znn: +List<Nat>, +dels: +List<Delegation>, +snaps: +List<EpochSnap>, +es: +List<Entity>, +terms: +List<TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat) -> Out:
  match c:
    case NoReward{}:
      Refused{}
    case Paid{amt, rdeps1}:
      Accepted{State{znn, dels, snaps, es, terms, ce, pe, se, ste, Deposits.set(role, deps, rdeps1), L.Bal.credit(acc, pay, amt), bt, sdp, st, mep}}

def step(+s: State, +a: Action) -> Out:
  match s a:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} Delegate{backer, pillar}:
      Step.delegate(Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar)
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} Undelegate{backer}:
      Step.undelegate(Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} UpdatePillar{id, caller, gb, gd}:
      Step.update_pillar(Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} Revoke{id, caller}:
      Step.ent(Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} AdvanceEpoch{}:
      Accepted{State{znn, dels, Con{EpochSnap{ce, dels, znn}, snaps}, es, terms, 1n+ce, pe, se, ste, deps, pay, bt, sdp, st, mep}}
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} SettlePillar{bb, db}:
      +n = Settle.count(sdp, mep, pe, ce)
      +res = Settle.pillar_loop(n, pe, es, snaps, dels, znn, st, terms, bb, db, Deposits.get(Pillar{}, deps), bt)
      Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep)
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} SettleSentinel{budget}:
      +n = Settle.count(sdp, mep, se, ce)
      +res = Settle.pool_loop(Sentinel{}, n, se, es, budget, Deposits.get(Sentinel{}, deps), bt)
      Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep)
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} SettleStake{budget}:
      +n = Settle.count(sdp, mep, ste, ce)
      +res = Settle.pool_loop(Stake{}, n, ste, es, budget, Deposits.get(Stake{}, deps), bt)
      Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep)
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} Collect{role, acc}:
      Step.collect(Bal.drain(acc, Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc)

def keep(+s: State, +o: Out) -> State:
  match o:
    case Refused{}:
      s
    case Accepted{state}:
      state

def apply(+s: State, +a: Action) -> State:
  keep(s, step(s, a))

def run(+as: +List<Action>, +s: State) -> State:
  match as:
    case Nil{}:
      s
    case Con{a, t}:
      run(t, apply(s, a))

# State measures
# --------------

def total_znn(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      L.Bal.sum(znn)

def total_delegated(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      Dels.total_weight(dels, znn)

def total_rewards(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      Nat.add(L.Bal.sum(pay), Deposits.sum(deps))

def budget_of(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      bt

def payouts_of(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      L.Bal.sum(pay)

def cur_epoch_of(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      ce

def pillar_ep_of(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      pe

def sentinel_ep_of(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      se

def stake_ep_of(+s: State) -> Nat:
  match s:
    case State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      ste
