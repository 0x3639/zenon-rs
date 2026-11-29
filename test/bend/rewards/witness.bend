import Base
import ../ledger/ledger.bend as L
import ./rewards.bend as R

# One witness per rewards mutant in mutants.py: a single case of a named law,
# computed directly on rewards.bend (without importing LAWS.bend or PROOF.bend).
# Every witness must print True on the model and False with its mutant applied.

def entities() -> +List<R.Entity>:
  [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 50n, 50n}, R.Entity{1n, R.Pillar{}, 3n, False{}, Some{0n}, True{}, 2n, 2n, 0n, 0n, 0n, 0n}, R.Entity{2n, R.Pillar{}, 6n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 0n}, R.Entity{3n, R.Sentinel{}, 4n, True{}, None{}, True{}, 1n, 0n, 1n, 1n, 0n, 0n}, R.Entity{4n, R.Sentinel{}, 5n, True{}, None{}, False{}, 1n, 0n, 1n, 1n, 0n, 0n}, R.Entity{5n, R.Stake{}, 6n, True{}, None{}, True{}, 1n, 0n, 0n, 0n, 0n, 0n}]

def start() -> R.State:
  R.State{[0n, 10n, 5n, 0n, 0n, 0n, 0n], Nil{}, Nil{}, entities(), Nil{}, 0n, 0n, 0n, 0n, R.Deposits{[0n, 0n], [0n, 0n], [0n, 0n]}, [0n, 0n], 0n, False{}, False{}, 2n}

def due_state() -> R.State:
  R.State{[0n, 10n, 5n, 0n, 0n, 0n, 0n], Nil{}, Nil{}, entities(), Nil{}, 1n, 0n, 0n, 0n, R.Deposits{[0n, 0n], [0n, 0n], [0n, 0n]}, [0n, 0n], 0n, False{}, False{}, 2n}

def spork_due_3() -> R.State:
  R.State{[0n, 10n, 5n, 0n, 0n, 0n, 0n], Nil{}, Nil{}, entities(), Nil{}, 3n, 0n, 0n, 0n, R.Deposits{[0n, 0n], [0n, 0n], [0n, 0n]}, [0n, 0n], 0n, True{}, False{}, 2n}

def with_deposit() -> R.State:
  R.State{[0n, 10n, 5n, 0n, 0n, 0n, 0n], Nil{}, Nil{}, entities(), Nil{}, 1n, 1n, 0n, 0n, R.Deposits{[0n, 5n], [0n, 3n], [0n, 2n]}, [0n, 0n], 10n, False{}, False{}, 2n}

def is_refused(+o: R.Out) -> Bool:
  match o:
    case R.Refused{}:
      True{}
    case R.Accepted{state}:
      False{}

def no_reward(+c: R.Claimed) -> Bool:
  match c:
    case R.NoReward{}:
      True{}
    case R.Paid{amt, deps}:
      False{}

def drain_again(+c: R.Claimed, +acc: Nat) -> R.Claimed:
  match c:
    case R.NoReward{}:
      R.NoReward{}
    case R.Paid{amt, deps}:
      R.Bal.drain(acc, deps)

def not_updated(+r: R.EntOut) -> Bool:
  match r:
    case R.NoEnt{}:
      True{}
    case R.UpdatedEnt{es}:
      False{}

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

def dels_of(+s: R.State) -> +List<R.Delegation>:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      dels

def deposits_of(+s: R.State) -> R.Deposits:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      deps

def same_nats(+xs: +List<Nat>, +ys: +List<Nat>) -> Bool:
  match xs ys:
    case Nil{} Nil{}:
      True{}
    case Nil{} Con{b, u}:
      False{}
    case Con{a, t} Nil{}:
      False{}
    case Con{a, t} Con{b, u}:
      Bool.and(Nat.is_eq(a, b), same_nats(t, u))

def payouts_after(+o: R.Out, +other: +List<Nat>) -> +List<Nat>:
  match o:
    case R.Refused{}:
      other
    case R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}}:
      pay

# LAW 2 & LAW 3 & LAW 4: re-delegating backer 1 from pillar 0 to pillar 2 keeps
# unique backers and delegated weight == 10 <= total ZNN 15.
def redelegate_duplicates_entry() -> Bool:
  +s1 = R.run([R.Delegate{1n, 0n}, R.Delegate{1n, 2n}], start())
  Bool.and(R.Dels.unique_backers(dels_of(s1)), Nat.is_eq(R.total_delegated(s1), 10n))

# LAW 5: delegating then undelegating removes backer 1 cleanly.
def undelegate_keeps_del() -> Bool:
  +s1 = R.run([R.Delegate{1n, 0n}, R.Undelegate{1n}], start())
  Bool.not(R.Dels.has_backer(1n, dels_of(s1)))

# LAW 6: undelegated backer 2 delegating to revoked pillar 1 is refused.
def delegate_revoked_pillar() -> Bool:
  is_refused(R.step(start(), R.Delegate{2n, 1n}))

# LAW 7: UpdatePillar with give_block = 101 > 100 is refused.
def invalid_pillar_pct_accepted() -> Bool:
  is_refused(R.step(start(), R.UpdatePillar{0n, 0n, 101n, 50n}))

# LAW 9: entity revoked in epoch 0 receives 0 in epoch 1 (ep > rev_ep).
def post_revocation_earns() -> Bool:
  Nat.is_eq(R.Entity.pillar_block_reward(R.Entity{1n, R.Pillar{}, 3n, False{}, Some{0n}, True{}, 2n, 2n, 0n, 0n, 0n, 0n}, 1n, 10n, 2n), 0n)

# LAW 10: pre-revoked entity (active=False, rev_ep=None) receives 0.
def pre_revoked_earns() -> Bool:
  Nat.is_eq(R.Entity.pool_reward(R.Sentinel{}, R.Entity{3n, R.Sentinel{}, 4n, False{}, None{}, True{}, 1n, 0n, 1n, 1n, 0n, 0n}, 0n, 10n, 1n), 0n)

# LAW 10: ineligible sentinel (eligible=False) receives 0.
def ineligible_entity_earns() -> Bool:
  Nat.is_eq(R.Entity.pool_reward(R.Sentinel{}, R.Entity{4n, R.Sentinel{}, 5n, True{}, None{}, False{}, 1n, 0n, 1n, 1n, 0n, 0n}, 0n, 10n, 1n), 0n)

# LAW 11 (M3.3): Pillar with expected == 0 receives 0 block reward.
def zero_expected_pillar_earns() -> Bool:
  Nat.is_eq(R.Entity.pillar_block_reward(R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 0n, 0n, 0n, 0n, 0n}, 0n, 10n, 2n), 0n)

# LAW 12: exact 90% uptime (9 out of 10) fails strict >90% sentinel threshold.
def sentinel_90_pct_accepted() -> Bool:
  Bool.not(R.Sentinel.uptime_ok(9n, 10n))

# LAW 12 (M3.1): wired Sentinel >90% uptime inside SettleSentinel excludes 90% Sentinel.
def sentinel_uptime_state() -> R.State:
  R.State{Nil{}, Nil{}, Nil{}, [R.Entity{0n, R.Sentinel{}, 0n, True{}, None{}, True{}, 1n, 0n, 1n, 1n, 0n, 0n}, R.Entity{1n, R.Sentinel{}, 1n, True{}, None{}, True{}, 1n, 0n, 9n, 10n, 0n, 0n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, False{}, 2n}

def sentinel_uptime_unwired() -> Bool:
  same_nats(R.Deposits.get(R.Sentinel{}, deposits_of(R.run([R.AdvanceEpoch{}, R.SettleSentinel{4n}], sentinel_uptime_state()))), [4n])

# LAW 13: owner_share + backer_share == block_r + del_r for valid <=100 percentages.
def pillar_split_overpays() -> Bool:
  Nat.is_eq(Nat.add(R.Pillar.owner_share(2n, 2n, 50n, 50n), R.Pillar.backer_share(2n, 2n, 50n, 50n)), 4n)

# LAW 14 & LAW 17: SettlePillar(4, 0) keeps total_rewards <= budget_total.
def pillar_double_budget() -> Bool:
  +s1 = R.apply(due_state(), R.SettlePillar{4n, 0n})
  Nat.is_le(R.total_rewards(s1), R.budget_of(s1))

# LAW 15 & LAW 17: SettleSentinel(3) keeps total_rewards <= budget_total.
def sentinel_double_budget() -> Bool:
  +s1 = R.apply(due_state(), R.SettleSentinel{3n})
  Nat.is_le(R.total_rewards(s1), R.budget_of(s1))

# LAW 16 & LAW 17: SettleStake(2) keeps total_rewards <= budget_total.
def stake_double_budget() -> Bool:
  +s1 = R.apply(due_state(), R.SettleStake{2n})
  Nat.is_le(R.total_rewards(s1), R.budget_of(s1))

# LAW 19: draining acc 1's deposit leaves 0 so immediate second drain is NoReward.
def double_claim_leaves_deposit() -> Bool:
  no_reward(drain_again(R.Bal.drain(1n, [0n, 5n]), 1n))

# LAW 20: collecting when deposit is 0 is refused.
def collect_zero_accepted() -> Bool:
  is_refused(R.step(start(), R.Collect{R.Pillar{}, 1n}))

# LAW 22: collecting Pillar deposit 5 for acc 1 credits exact [0, 5] to payouts.
def collect_double_payout() -> Bool:
  same_nats(payouts_after(R.step(with_deposit(), R.Collect{R.Pillar{}, 1n}), [0n, 5n]), [0n, 5n])

def collect_wrong_account() -> Bool:
  same_nats(payouts_after(R.step(with_deposit(), R.Collect{R.Pillar{}, 1n}), [0n, 5n]), [0n, 5n])

# LAW 23 (H1.3): collecting Pillar deposit leaves Sentinel & Stake deposits untouched.
def collect_drains_other_contract() -> Bool:
  +s1 = R.apply(with_deposit(), R.Collect{R.Pillar{}, 1n})
  Bool.and(same_nats(R.Deposits.get(R.Sentinel{}, deposits_of(s1)), [0n, 3n]), same_nats(R.Deposits.get(R.Stake{}, deposits_of(s1)), [0n, 2n]))

# LAW 25 & LAW 26 (H1.1): settling when not due (ep == cur_epoch) is a no-op (ep stays 0, budget stays 0).
def settle_pillar_not_due() -> Bool:
  +s1 = R.apply(start(), R.SettlePillar{4n, 0n})
  Bool.and(Nat.is_eq(R.pillar_ep_of(s1), 0n), Nat.is_eq(R.budget_of(s1), 0n))

def settle_sentinel_not_due() -> Bool:
  +s1 = R.apply(start(), R.SettleSentinel{3n})
  Bool.and(Nat.is_eq(R.sentinel_ep_of(s1), 0n), Nat.is_eq(R.budget_of(s1), 0n))

def settle_stake_not_due() -> Bool:
  +s1 = R.apply(start(), R.SettleStake{2n})
  Bool.and(Nat.is_eq(R.stake_ep_of(s1), 0n), Nat.is_eq(R.budget_of(s1), 0n))

# LAW 27 (H1.1): post-spork SettlePillar settles at most max_ep_per_call (2) of 3 due epochs.
def settle_ignores_spork_cap() -> Bool:
  Nat.is_le(R.pillar_ep_of(R.apply(spork_due_3(), R.SettlePillar{4n, 0n})), 2n)

# LAW 29: settling due Pillar epoch 0 advances pillar_ep to 1.
def pillar_ratchet_stuck() -> Bool:
  Nat.is_eq(R.pillar_ep_of(R.apply(due_state(), R.SettlePillar{4n, 0n})), 1n)

# LAW 30: account 2 (not owner 0) cannot revoke pillar 0.
def revoke_by_anyone() -> Bool:
  not_updated(R.Entities.revoke(entities(), 0n, 2n, 0n))

# LAW 30: owner 3 cannot revoke already-revoked pillar 1 a second time.
def revoke_twice_allowed() -> Bool:
  not_updated(R.Entities.revoke(entities(), 1n, 3n, 0n))

# LAW 30: revoking active pillar 0 sets it inactive.
def revoke_keeps_active() -> Bool:
  Bool.not(active_after_revoke(R.Entities.revoke(entities(), 0n, 0n, 0n), 0n))

# LAW 31 (H1.2): SettlePillar uses epoch-0 snapshot even after backer 1 undelegates.
def snap_state() -> R.State:
  R.State{[0n, 2n], Nil{}, Nil{}, [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 100n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, False{}, 2n}

def settle_uses_live_dels() -> Bool:
  same_nats(R.Deposits.get(R.Pillar{}, deposits_of(R.run([R.Delegate{1n, 0n}, R.AdvanceEpoch{}, R.Undelegate{1n}, R.SettlePillar{0n, 4n}], snap_state()))), [0n, 4n])

# LAW 32 (M3.2): EpochRewardTermsSpork protects unsettled epochs 0 & 1 after UpdatePillar in epoch 1.
def terms_state() -> R.State:
  R.State{[0n, 2n], [R.Delegation{1n, 0n}], Nil{}, [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 100n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, True{}, 2n}

def terms_spork_ignored() -> Bool:
  same_nats(R.Deposits.get(R.Pillar{}, deposits_of(R.run([R.AdvanceEpoch{}, R.UpdatePillar{0n, 0n, 0n, 0n}, R.SettlePillar{0n, 4n}, R.AdvanceEpoch{}, R.AdvanceEpoch{}, R.SettlePillar{0n, 4n}], terms_state()))), [4n, 8n])

def terms_schedule_immediate() -> Bool:
  same_nats(R.Deposits.get(R.Pillar{}, deposits_of(R.run([R.AdvanceEpoch{}, R.UpdatePillar{0n, 0n, 0n, 0n}, R.SettlePillar{0n, 4n}, R.AdvanceEpoch{}, R.AdvanceEpoch{}, R.SettlePillar{0n, 4n}], terms_state()))), [4n, 8n])

# LAW 33 (M3.3): Pillar produced/expected ratio scales DelegationReward (1/2 -> 2, 2/2 -> 4).
def prod_state() -> R.State:
  R.State{[0n, 2n, 2n, 0n], [R.Delegation{1n, 0n}, R.Delegation{2n, 1n}], Nil{}, [R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, 1n, 2n, 0n, 0n, 0n, 0n}, R.Entity{1n, R.Pillar{}, 3n, True{}, None{}, True{}, 2n, 2n, 0n, 0n, 0n, 0n}], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, False{}, 2n}

def pillar_ignores_produced_ratio() -> Bool:
  same_nats(R.Deposits.get(R.Pillar{}, deposits_of(R.run([R.AdvanceEpoch{}, R.SettlePillar{0n, 8n}], prod_state()))), [2n, 0n, 0n, 4n])

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("redelegate-duplicates-entry " ++ Bool.show(redelegate_duplicates_entry()))
    IO.print("undelegate-keeps-del " ++ Bool.show(undelegate_keeps_del()))
    IO.print("delegate-revoked-pillar " ++ Bool.show(delegate_revoked_pillar()))
    IO.print("invalid-pillar-pct-accepted " ++ Bool.show(invalid_pillar_pct_accepted()))
    IO.print("post-revocation-earns " ++ Bool.show(post_revocation_earns()))
    IO.print("pre-revoked-earns " ++ Bool.show(pre_revoked_earns()))
    IO.print("ineligible-entity-earns " ++ Bool.show(ineligible_entity_earns()))
    IO.print("zero-expected-pillar-earns " ++ Bool.show(zero_expected_pillar_earns()))
    IO.print("sentinel-90-pct-accepted " ++ Bool.show(sentinel_90_pct_accepted()))
    IO.print("sentinel-uptime-unwired " ++ Bool.show(sentinel_uptime_unwired()))
    IO.print("pillar-split-overpays " ++ Bool.show(pillar_split_overpays()))
    IO.print("pillar-double-budget " ++ Bool.show(pillar_double_budget()))
    IO.print("sentinel-double-budget " ++ Bool.show(sentinel_double_budget()))
    IO.print("stake-double-budget " ++ Bool.show(stake_double_budget()))
    IO.print("double-claim-leaves-deposit " ++ Bool.show(double_claim_leaves_deposit()))
    IO.print("collect-zero-accepted " ++ Bool.show(collect_zero_accepted()))
    IO.print("collect-double-payout " ++ Bool.show(collect_double_payout()))
    IO.print("collect-wrong-account " ++ Bool.show(collect_wrong_account()))
    IO.print("collect-drains-other-contract " ++ Bool.show(collect_drains_other_contract()))
    IO.print("settle-pillar-not-due " ++ Bool.show(settle_pillar_not_due()))
    IO.print("settle-sentinel-not-due " ++ Bool.show(settle_sentinel_not_due()))
    IO.print("settle-stake-not-due " ++ Bool.show(settle_stake_not_due()))
    IO.print("settle-ignores-spork-cap " ++ Bool.show(settle_ignores_spork_cap()))
    IO.print("pillar-ratchet-stuck " ++ Bool.show(pillar_ratchet_stuck()))
    IO.print("revoke-by-anyone " ++ Bool.show(revoke_by_anyone()))
    IO.print("revoke-twice-allowed " ++ Bool.show(revoke_twice_allowed()))
    IO.print("revoke-keeps-active " ++ Bool.show(revoke_keeps_active()))
    IO.print("settle-uses-live-dels " ++ Bool.show(settle_uses_live_dels()))
    IO.print("terms-spork-ignored " ++ Bool.show(terms_spork_ignored()))
    IO.print("terms-schedule-immediate " ++ Bool.show(terms_schedule_immediate()))
    IO.print("pillar-ignores-produced-ratio " ++ Bool.show(pillar_ignores_produced_ratio()))
