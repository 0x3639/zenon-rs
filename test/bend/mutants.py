#!/usr/bin/env python3
"""Deliberate faults for the Bend models, used by run.sh.

A law that is proven about a model says something only if a wrong model
would fail it. Each mutant below puts one fault into a copy of the model;
run.sh then requires `bend PROOF.bend` to print SOME PROOFS FAIL and, for
every witnessed rule, requires the mutant's witness in `witness.bend` to
evaluate to True on the unchanged model and False on the mutant.

    mutants.py --list <rule>                       name<TAB>description, one per line
    mutants.py --apply <rule> <name> <copy dir>    edit the copy of test/bend in place
    mutants.py --judge <rule> <name> <dir>         one line of verdict for run.sh, from
                                                   the files run.sh left in <dir>; exit 1
                                                   unless the mutant is caught

A mutant is named within its rule, so two rules may use the same name.

A mutant is chosen so that a law is false with it, not merely so that the
proof text no longer fits. A mutant replaces one exact piece of text. If the
model changes and the text is no longer there, --apply stops with an error,
so a mutant cannot go stale without anyone noticing.
"""
import os
import re
import sys

MUTANTS = {
    "ledger": [
        ("no-balance-check", "a send above the balance is accepted", "ledger.bend",
         "    case False{}:\n      None{}\n    case True{}:\n      Some{Nat.sub(h, amt)}",
         "    case False{}:\n      Some{0n}\n    case True{}:\n      Some{Nat.sub(h, amt)}"),
        ("no-debit", "a send leaves the sender's balance as it was", "ledger.bend",
         "    case True{}:\n      Some{Nat.sub(h, amt)}",
         "    case True{}:\n      Some{h}"),
        ("no-received-check", "a send can be received again by the same account", "ledger.bend",
         "  match seen:\n    case True{}:\n      Miss{}",
         "  match seen:\n    case True{}:\n      Hit{amount, Con{Send{id, to, amount, True{}, Con{acc, got}}, t}}"),
        ("no-received-mark", "a receive leaves no mark", "ledger.bend",
         "      Hit{amount, Con{Send{id, to, amount, True{}, Con{acc, got}}, t}}",
         "      Hit{amount, Con{Send{id, to, amount, True{}, got}, t}}"),
        ("no-recipient-rule", "any account may receive a send", "ledger.bend",
         "  match mine:\n    case False{}:\n      Miss{}",
         "  match mine:\n    case False{}:\n      Sends.recv.c3(Sends.mem(acc, got), acc, id, to, amount, got, t)"),
        ("double-credit", "a receive credits twice the amount", "ledger.bend",
         "Accepted{State{Bal.credit(acc, bals, amount),",
         "Accepted{State{Bal.credit(acc, bals, Nat.add(amount, amount)),"),
        ("credit-wrong-account", "a receive credits another account than the receiver", "ledger.bend",
         "Accepted{State{Bal.credit(acc, bals, amount),",
         "Accepted{State{Bal.credit(1n+acc, bals, amount),"),
        ("debit-wrong-account", "a send is taken from the addressee, not from the sender", "ledger.bend",
         "Step.snd.pay(Bal.debit(from, bals, amount),",
         "Step.snd.pay(Bal.debit(to, bals, amount),"),
        ("send-to-wrong-account", "a send is recorded as addressed to its sender", "ledger.bend",
         "Con{Send{next, to, amount, False{}, Nil{}}, sends}",
         "Con{Send{next, from, amount, False{}, Nil{}}, sends}"),
        ("receive-unconfirmed", "a send no momentum has confirmed can be received", "ledger.bend",
         "  match conf:\n    case False{}:\n      Miss{}",
         "  match conf:\n    case False{}:\n      Sends.recv.c2(Bool.or(Bool.not(strict), Nat.is_eq(to, acc)), acc, id, to, amount, got, t)"),
        ("receive-confirms-others", "a receive also confirms every older send", "ledger.bend",
         "      Hit{amount, Con{Send{id, to, amount, True{}, Con{acc, got}}, t}}",
         "      Hit{amount, Con{Send{id, to, amount, True{}, Con{acc, got}}, Sends.confirm(t)}}"),
        ("momentum-redirects", "a momentum moves each send to the next account", "ledger.bend",
         "    case Send{id, to, amount, conf, got}:\n      Send{id, to, amount, True{}, got}",
         "    case Send{id, to, amount, conf, got}:\n      Send{id, 1n+to, amount, True{}, got}"),
        ("send-keeps-number", "a send does not move the count of sends on, so the next one gets its number", "ledger.bend",
         "sends}, 1n+next}}",
         "sends}, next}}"),
        ("no-height-check", "a send is accepted at any height", "ledger.bend",
         "Step.snd(Nat.is_eq(height, 1n+Bal.get(from, heights)), bals",
         "Step.snd(True{}, bals"),
        ("height-not-raised", "a send leaves its account's height as it was", "ledger.bend",
         "Accepted{State{bals, Bal.credit(from, heights, 1n),",
         "Accepted{State{bals, heights,"),
        ("send-not-recorded", "a send records twice its amount in transit", "ledger.bend",
         "Con{Send{next, to, amount, False{}, Nil{}}, sends}",
         "Con{Send{next, to, Nat.add(amount, amount), False{}, Nil{}}, sends}"),
    ],
    "escrow": [
        ("unlock-keeps-entry", "an unlock pays and leaves the entry in place", "escrow.bend",
         "Entries.here(Entries.may_unlock(key, now, expiry), payee, amount, t)",
         "Entries.here(Entries.may_unlock(key, now, expiry), payee, amount, Con{Entry{id, maker, payee, amount, expiry}, t})"),
        ("reclaim-keeps-entry", "a reclaim pays and leaves the entry in place", "escrow.bend",
         "Entries.here(Entries.may_reclaim(from, maker, now, expiry), maker, amount, t)",
         "Entries.here(Entries.may_reclaim(from, maker, now, expiry), maker, amount, Con{Entry{id, maker, payee, amount, expiry}, t})"),
        ("claim-keeps-entry", "a PTLC unlock pays and leaves the entry in place", "escrow.bend",
         "Entries.here(Entries.may_claim(key, now, expiry), to, amount, t)",
         "Entries.here(Entries.may_claim(key, now, expiry), to, amount, Con{Entry{id, maker, payee, amount, expiry}, t})"),
        ("cancel-keeps-amount", "a stake cancel pays and leaves the amount in the entry", "escrow.bend",
         "maker, amount, Con{Entry{id, maker, payee, 0n, expiry}, t})",
         "maker, amount, Con{Entry{id, maker, payee, amount, expiry}, t})"),
        ("refund-doubled", "a failed call gives back twice the amount", "escrow.bend",
         "Accepted{Vault{L.Bal.credit(from, bals, amount), entries, now, next}}",
         "Accepted{Vault{L.Bal.credit(from, bals, Nat.add(amount, amount)), entries, now, next}}"),
        ("refund-missing", "a failed call keeps the amount", "escrow.bend",
         "Accepted{Vault{L.Bal.credit(from, bals, amount), entries, now, next}}",
         "Accepted{Vault{bals, entries, now, next}}"),
        ("payout-from-another", "an unlock pays the amount of the entry and of the next one", "escrow.bend",
         "Entries.here(Entries.may_unlock(key, now, expiry), payee, amount, t)",
         "Entries.here(Entries.may_unlock(key, now, expiry), payee, Nat.add(amount, Entries.held(t)), Nil{})"),
        ("claim-after-expiry", "a PTLC unlock pays after the expiry", "escrow.bend",
         "def Entries.may_claim(+key: Bool, +now: Nat, +expiry: Nat) -> Bool:\n  Bool.and(key, Nat.is_lt(now, expiry))",
         "def Entries.may_claim(+key: Bool, +now: Nat, +expiry: Nat) -> Bool:\n  key"),
        ("failed-call-refused", "a failed call the balance covers is refused instead of refunded", "escrow.bend",
         "    case Some{bals}:\n      Accepted{Vault{L.Bal.credit(from, bals, amount), entries, now, next}}",
         "    case Some{bals}:\n      Refused{}"),
        ("second-cancel-refused", "a cancel of a cancelled stake is refused", "escrow.bend",
         "Entries.here(Entries.may_reclaim(from, maker, now, expiry), maker, amount, Con{Entry{id, maker, payee, 0n, expiry}, t})",
         "Entries.here(Bool.and(Entries.may_reclaim(from, maker, now, expiry), Nat.is_gt(amount, 0n)), maker, amount, Con{Entry{id, maker, payee, 0n, expiry}, t})"),
        ("payout-doubled", "a payout credits twice the entry's amount", "escrow.bend",
         "Accepted{Vault{L.Bal.credit(to, bals, amount), entries, now, next}}",
         "Accepted{Vault{L.Bal.credit(to, bals, Nat.add(amount, amount)), entries, now, next}}"),
        ("entry-doubled", "a create records twice the amount it took", "escrow.bend",
         "Con{Entry{next, from, payee, amount, expiry}, entries}",
         "Con{Entry{next, from, payee, Nat.add(amount, amount), expiry}, entries}"),
        ("payout-drops-another", "paying one entry removes another one as well", "escrow.bend",
         "      Paid{to, amount, Con{e, entries}}",
         "      Paid{to, amount, entries}"),
        ("reclaim-before-expiry", "the maker can reclaim before the expiry", "escrow.bend",
         "  Bool.and(Nat.is_eq(from, maker), Nat.is_ge(now, expiry))",
         "  Nat.is_eq(from, maker)"),
        ("reclaim-by-anyone", "any account can reclaim after the expiry", "escrow.bend",
         "  Bool.and(Nat.is_eq(from, maker), Nat.is_ge(now, expiry))",
         "  Nat.is_ge(now, expiry)"),
        ("unlock-without-preimage", "an unlock with the wrong preimage pays", "escrow.bend",
         "def Entries.may_unlock(+key: Bool, +now: Nat, +expiry: Nat) -> Bool:\n  Bool.and(key, Nat.is_lt(now, expiry))",
         "def Entries.may_unlock(+key: Bool, +now: Nat, +expiry: Nat) -> Bool:\n  Nat.is_lt(now, expiry)"),
        ("unlock-after-expiry", "an unlock after the expiry pays", "escrow.bend",
         "def Entries.may_unlock(+key: Bool, +now: Nat, +expiry: Nat) -> Bool:\n  Bool.and(key, Nat.is_lt(now, expiry))",
         "def Entries.may_unlock(+key: Bool, +now: Nat, +expiry: Nat) -> Bool:\n  key"),
    ],
    "plasma": [
        ("fuse-double-fused", "fusing credits twice the fused plasma to the beneficiary", "plasma.bend",
         "L.Bal.credit(ben, fused, amount),",
         "L.Bal.credit(ben, fused, Nat.add(amount, amount)),"),
        ("cancel-keeps-fused", "cancelling refunds QSR without debiting beneficiary fused plasma", "plasma.bend",
         "Step.cancel.debit(L.Bal.debit(ben, fused, amount), bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount)",
         "Step.cancel.debit(Some{fused}, bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount)"),
        ("cancel-keeps-entry", "cancelling a fusion leaves the entry in place", "plasma.bend",
         "Fusions.here(Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t)",
         "Fusions.here(Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, Con{Fusion{id, owner, ben, amount, expiry}, t})"),
        ("cancel-by-anyone", "any account can cancel another account's expired fusion", "plasma.bend",
         "  Bool.and(Nat.is_eq(from, owner), Nat.is_ge(height, expiry))",
         "  Nat.is_ge(height, expiry)"),
        ("cancel-before-expiry", "the fusion owner can cancel before expiry", "plasma.bend",
         "  Bool.and(Nat.is_eq(from, owner), Nat.is_ge(height, expiry))",
         "  Nat.is_eq(from, owner)"),
        ("fuse-below-min-accepted", "fusing below fuse_min is accepted", "plasma.bend",
         "Bool.and(Nat.is_gt(amount, 0n), Bool.and(Nat.is_ge(amount, fuse_min), Bool.and(Nat.is_gt(fuse_unit, 0n), Nat.is_eq(Nat.mod(amount, fuse_unit), 0n))))",
         "Bool.and(Nat.is_gt(amount, 0n), Bool.and(Nat.is_gt(fuse_unit, 0n), Nat.is_eq(Nat.mod(amount, fuse_unit), 0n)))"),
        ("fuse-non-multiple-accepted", "fusing an amount not divisible by fuse_unit is accepted", "plasma.bend",
         "Bool.and(Nat.is_gt(amount, 0n), Bool.and(Nat.is_ge(amount, fuse_min), Bool.and(Nat.is_gt(fuse_unit, 0n), Nat.is_eq(Nat.mod(amount, fuse_unit), 0n))))",
         "Bool.and(Nat.is_gt(amount, 0n), Bool.and(Nat.is_ge(amount, fuse_min), Nat.is_gt(fuse_unit, 0n)))"),
        ("zero-plasma-accepted", "zero-plasma and below-threshold blocks are accepted on Submit", "plasma.bend",
         "      +ok_enough = Nat.is_ge(total_p, base)\n      +ok = Bool.and(ok_base, Bool.and(ok_fused, Bool.and(ok_pow, Bool.and(ok_cap, ok_enough))))",
         "      +ok_enough = {True{} : Bool}\n      +ok = Bool.and(ok_base, Bool.and(ok_fused, Bool.and(ok_pow, Bool.and(ok_cap, ok_enough))))"),
        ("zero-base-accepted", "zero-base blocks are accepted on Submit", "plasma.bend",
         "      +ok_base = Nat.is_gt(base, 0n)\n      +ok_fused = Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc)\n      +ok_pow = Pow.valid(True{},",
         "      +ok_base = {True{} : Bool}\n      +ok_fused = Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc)\n      +ok_pow = Pow.valid(True{},"),
        ("over-max-plasma-accepted", "blocks above max_block_plasma are accepted on Submit", "plasma.bend",
         "      +ok_pow = Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest)\n      +ok_cap = Nat.is_le(total_p, max_p)",
         "      +ok_pow = Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest)\n      +ok_cap = {True{} : Bool}"),
        ("unbacked-fusion-accepted", "blocks spending unbacked fused plasma are accepted", "plasma.bend",
         "    case 1n+fp:\n      Nat.is_le(Nat.add(spent, 1n+fp), Nat.min(have, max_fused_acc))",
         "    case 1n+fp:\n      True{}"),
        ("fusion-cap-dropped", "per-account fusion plasma cap max_fused_acc is dropped", "plasma.bend",
         "    case 1n+fp:\n      Nat.is_le(Nat.add(spent, 1n+fp), Nat.min(have, max_fused_acc))",
         "    case 1n+fp:\n      Nat.is_le(Nat.add(spent, 1n+fp), have)"),
        ("dp-price-not-enforced", "Dynamic Plasma multiplier pricing is skipped on Confirm post-spork", "plasma.bend",
         "    case True{} Prices{fp, wp, sc}:\n      Nat.is_ge(Nat.mul(Nat.add(Nat.mul(fused_req, wp), Nat.mul(pow_plasma, fp)), sc), Nat.mul(Nat.mul(base, fp), wp))",
         "    case True{} Prices{fp, wp, sc}:\n      True{}"),
        ("compute-base-wrong-split", "nominal base plasma attribution double-counts base plasma on mixed blocks", "plasma.bend",
         "      BaseSplit{bf, Nat.sub(base, bf)}",
         "      BaseSplit{bf, base}"),
        ("pow-target-inverted", "unsigned PoW target decreases with difficulty instead of increasing", "plasma.bend",
         "    case 1n+dp:\n      Nat.sub(space, Nat.div(space, 1n+dp))",
         "    case 1n+dp:\n      Nat.div(space, 1n+dp)"),
        ("strict-pow-cap-dropped", "pool admission Submit forgets strictPoW pre-spork and falls back to legacy PoW", "plasma.bend",
         "      Pow.valid.nonzero(Bool.or(strict_pow, enforced), space, half, max_diff_dp, 1n+dp, digest)",
         "      Pow.valid.nonzero(enforced, space, half, max_diff_dp, 1n+dp, digest)"),
        ("post-spork-no-pow-cap", "post-spork difficulty cap max_diff_dp is dropped", "plasma.bend",
         "    case True{}:\n      Bool.and(Nat.is_le(diff, max_diff_dp), Nat.is_ge(digest, Pow.target(space, diff)))",
         "    case True{}:\n      Nat.is_ge(digest, Pow.target(space, diff))"),
        ("post-spork-bad-nonce-accepted", "post-spork invalid PoW nonce below target is accepted", "plasma.bend",
         "    case True{}:\n      Bool.and(Nat.is_le(diff, max_diff_dp), Nat.is_ge(digest, Pow.target(space, diff)))",
         "    case True{}:\n      Nat.is_le(diff, max_diff_dp)"),
        ("pre-spork-confirm-uses-unsigned", "pre-spork Confirm uses unsigned PoW target instead of legacy replay target", "plasma.bend",
         "    case False{}:\n      Nat.is_ge(digest, Pow.target_legacy(space, half, diff))",
         "    case False{}:\n      Nat.is_ge(digest, Pow.target(space, diff))"),
        ("confirm-below-threshold-accepted", "Confirm accepts blocks with total plasma below base", "plasma.bend",
         "      +ok_enough = Nat.is_ge(total_p, base)\n      +ok_price = Dp.valid_price(",
         "      +ok_enough = {True{} : Bool}\n      +ok_price = Dp.valid_price("),
        ("max-base-in-mom-dropped", "Confirm drops the MaxBasePlasmaInMomentum cap post-spork", "plasma.bend",
         "      +ok_price = Dp.valid_price(enforced, base, fused_req, pow_p, prices)\n      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))\n      +ok = Bool.and(ok_base,",
         "      +ok_price = Dp.valid_price(enforced, base, fused_req, pow_p, prices)\n      +ok_mom = {True{} : Bool}\n      +ok = Bool.and(ok_base,"),
        ("tick-clears-unconfirmed-used", "Tick clears uncommitted used plasma even for unconfirmed pending blocks", "plasma.bend",
         "Accepted{State{bals, fused, used1, fusions, kept, 1n+height, next, spork, next_prices, 0n, 0n, params}}",
         "Accepted{State{bals, fused, Nil{}, fusions, kept, 1n+height, next, spork, next_prices, 0n, 0n, params}}"),
        ("tick-never-advances-prices", "Tick forgets to advance Dynamic Plasma prices on momentum close", "plasma.bend",
         "Accepted{State{bals, fused, used1, fusions, kept, 1n+height, next, spork, next_prices, 0n, 0n, params}}",
         "Accepted{State{bals, fused, used1, fusions, kept, 1n+height, next, spork, prices, 0n, 0n, params}}"),
        ("tick-keeps-mom-totals", "Tick fails to reset momentum base plasma totals to zero", "plasma.bend",
         "Accepted{State{bals, fused, used1, fusions, kept, 1n+height, next, spork, next_prices, 0n, 0n, params}}",
         "Accepted{State{bals, fused, used1, fusions, kept, 1n+height, next, spork, next_prices, mf1, mp1, params}}"),
        ("prices-move-before-spork", "Dynamic Plasma prices adjust before DynamicPlasmaSpork is enforced", "plasma.bend",
         "    case False{} Prices{fp, wp, sc}:\n      Prices{fp, wp, sc}",
         "    case False{} Prices{fp, wp, sc}:\n      Prices{Dp.next_price(fp, mom_fused, ft, sc, pct, denom), Dp.next_price(wp, mom_pow, pt, sc, pct, denom), sc}"),
        ("select-same-account-skip-dropped", "Select.blocks ignores the per-address skipped set and confirms later blocks after a gap", "plasma.bend",
         "      +not_skipped = Bool.not(Addr.mem(from, skipped))",
         "      +not_skipped = {True{} : Bool}"),
        ("select-does-not-mark-skipped", "Select.blocks forgets to record a skipped address in the skipped set", "plasma.bend",
         "      Select.prepend(PendingBlock{from, base, fused_req, diff, digest}, go(used, Con{from, skipped}, mf, mp))",
         "      Select.prepend(PendingBlock{from, base, fused_req, diff, digest}, go(used, skipped, mf, mp))"),
        ("confirm-mutates-mom-totals", "standalone Confirm mutates momentum base plasma totals instead of remaining stateless", "plasma.bend",
         "    case True{}:\n      Accepted{State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}}",
         "    case True{}:\n      Accepted{State{bals, fused, used, fusions, pending, height, next, spork, prices, 1n+mf, mp, params}}"),
        ("spork-reactivate-allowed", "an already-activated spork can be re-activated", "plasma.bend",
         "Spork.activate.go(Bool.and(Nat.is_eq(caller, admin), Bool.not(active)), height, delay)",
         "Spork.activate.go(Nat.is_eq(caller, admin), height, delay)"),
        ("spork-unauthorized-activate", "any account can activate the spork", "plasma.bend",
         "Spork.activate.go(Bool.and(Nat.is_eq(caller, admin), Bool.not(active)), height, delay)",
         "Spork.activate.go(Bool.not(active), height, delay)"),
        ("spork-zero-delay", "ActivateSpork enforces immediately without adding spork_delay", "plasma.bend",
         "      Some{Spork{True{}, Nat.add(height, delay)}}",
         "      Some{Spork{True{}, height}}"),
        ("spork-enforced-at-height-1", "spork enforcement drops the height != 1 genesis guard", "plasma.bend",
         "      Bool.and(Nat.is_gt(height, 1n), Bool.and(active, Nat.is_ge(height, eh)))",
         "      Bool.and(active, Nat.is_ge(height, eh))"),
        ("spork-enforced-before-height", "spork is enforced immediately before its enforcement height", "plasma.bend",
         "      Bool.and(Nat.is_gt(height, 1n), Bool.and(active, Nat.is_ge(height, eh)))",
         "      Bool.and(Nat.is_gt(height, 1n), active)"),
        ("dp-floor-dropped", "Dynamic Plasma price update drops the MinResourcePrice floor", "plasma.bend",
         "  Nat.max(scale, Nat.max(Nat.sub(cur, delta), min_next))",
         "  Nat.max(Nat.sub(cur, delta), min_next)"),
        ("dp-step-up-lowers", "above-target congestion subtracts delta and lowers Dynamic Plasma price", "plasma.bend",
         "  Nat.max(scale, Nat.min(Nat.add(cur, delta), max_next))",
         "  Nat.max(scale, Nat.min(Nat.sub(cur, delta), max_next))"),
        ("dp-step-down-uses-quo", "under-target price step-down uses truncated Quo instead of Euclidean Div", "plasma.bend",
         "  +delta = Nat.div_ceil(Nat.div_ceil(Nat.mul(cur, Nat.sub(target, used)), target), denom)",
         "  +delta = Nat.div(Nat.div(Nat.mul(cur, Nat.sub(target, used)), target), denom)"),
        ("tick-drops-height", "a momentum tick resets height to zero instead of advancing it", "plasma.bend",
         "Accepted{State{bals, fused, used1, fusions, kept, 1n+height, next, spork, next_prices, 0n, 0n, params}}",
         "Accepted{State{bals, fused, used1, fusions, kept, 0n, next, spork, next_prices, 0n, 0n, params}}"),
    ],
    "rewards": [
        ("redelegate-duplicates-entry", "re-delegating appends a duplicate entry instead of replacing the backer's delegation", "rewards.bend",
         "def Dels.set(+ds: +List<Delegation>, +want: Nat, +new_p: Nat) -> +List<Delegation>:\n  match ds:\n    case Nil{}:\n      [Delegation{want, new_p}]\n    case Con{Delegation{b, p}, t}:\n      Dels.set.go(Nat.is_eq(b, want), b, p, new_p, t, Dels.set(t, want, new_p))",
         "def Dels.set(+ds: +List<Delegation>, +want: Nat, +new_p: Nat) -> +List<Delegation>:\n  Con{Delegation{want, new_p}, ds}"),
        ("undelegate-keeps-del", "undelegating leaves the DelegationInfo entry in place", "rewards.bend",
         "Dels.pick(Nat.is_eq(backer, want), Undone{pillar, t},",
         "Dels.pick(Nat.is_eq(backer, want), Undone{pillar, Con{Delegation{backer, pillar}, t}},"),
        ("delegate-revoked-pillar", "a backer can delegate to a revoked or unknown pillar", "rewards.bend",
         "Step.delegate(Entities.is_active_pillar(es, pillar), znn,",
         "Step.delegate(True{}, znn,"),
        ("invalid-pillar-pct-accepted", "UpdatePillar accepts give_block above 100", "rewards.bend",
         "Bool.and(Nat.is_le(new_gb, 100n), Nat.is_le(new_gd, 100n))",
         "Nat.is_le(new_gd, 100n)"),
        ("post-revocation-earns", "an entity revoked in an earlier epoch still earns rewards in later epochs", "rewards.bend",
         "    case False{} Some{re}:\n      Nat.is_le(ep, re)",
         "    case False{} Some{re}:\n      True{}"),
        ("pre-revoked-earns", "a pre-revoked inactive entity still earns epoch rewards", "rewards.bend",
         "    case False{} None{}:\n      False{}",
         "    case False{} None{}:\n      True{}"),
        ("ineligible-entity-earns", "an ineligible entity still counts toward epoch rewards", "rewards.bend",
         "Bool.and(Entity.active_in_epoch(active, rev_ep, ep), eligible)",
         "Entity.active_in_epoch(active, rev_ep, ep)"),
        ("zero-expected-pillar-earns", "a Pillar with expected == 0 still earns block rewards", "rewards.bend",
         "Bool.and(Entity.is_eligible(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, ep), Nat.is_gt(expected, 0n))",
         "Entity.is_eligible(Entity{id, role, owner, active, rev_ep, eligible, weight, expected, active_secs, epoch_dur, gb, gd}, ep)"),
        ("sentinel-90-pct-accepted", "sentinel uptime check accepts exact 90% instead of strictly >90%", "rewards.bend",
         "Nat.is_lt(Nat.mul(epoch_dur, 90n), Nat.mul(active_secs, 100n))",
         "Nat.is_le(Nat.mul(epoch_dur, 90n), Nat.mul(active_secs, 100n))"),
        ("sentinel-uptime-unwired", "SettleSentinel skips Sentinel.uptime_ok when computing sentinel weights", "rewards.bend",
         "    case Sentinel{}:\n      Sentinel.uptime_ok(active_secs, epoch_dur)",
         "    case Sentinel{}:\n      True{}"),
        ("pillar-split-overpays", "pillar owner share fails to subtract backer share", "rewards.bend",
         "Nat.sub(Nat.add(block_r, del_r), Pillar.backer_share(block_r, del_r, give_block, give_del))",
         "Nat.add(block_r, del_r)"),
        ("pillar-double-budget", "Pillar settlement distributes twice the authorized block budget", "rewards.bend",
         "Rewards.settle_pillars(ep, es, bb, tbw, db, tdw, ds, zs, spork_terms, terms, pdeps)",
         "Rewards.settle_pillars(ep, es, Nat.add(bb, bb), tbw, db, tdw, ds, zs, spork_terms, terms, pdeps)"),
        ("sentinel-double-budget", "Sentinel settlement distributes twice the authorized epoch budget", "rewards.bend",
         "      +rdeps1 = Rewards.settle_pool(k, ep, es, budget, tw, rdeps)",
         "      +rdeps1 = Rewards.settle_pool(k, ep, es, Bool.pick(Nat, Role.is_eq(k, Sentinel{}), Nat.add(budget, budget), budget), tw, rdeps)"),
        ("stake-double-budget", "Stake settlement distributes twice the authorized epoch budget", "rewards.bend",
         "      +rdeps1 = Rewards.settle_pool(k, ep, es, budget, tw, rdeps)",
         "      +rdeps1 = Rewards.settle_pool(k, ep, es, Bool.pick(Nat, Role.is_eq(k, Stake{}), Nat.add(budget, budget), budget), tw, rdeps)"),
        ("double-claim-leaves-deposit", "CollectReward pays without deleting/zeroing the account's RewardDeposit", "rewards.bend",
         "    case 1n+vp:\n      Paid{1n+vp, Con{0n, t}}",
         "    case 1n+vp:\n      Paid{1n+vp, Con{1n+vp, t}}"),
        ("collect-zero-accepted", "CollectReward accepts a zero RewardDeposit instead of refusing", "rewards.bend",
         "    case 0n:\n      NoReward{}\n    case 1n+vp:\n      Paid{1n+vp, Con{0n, t}}",
         "    case 0n:\n      Paid{0n, Con{0n, t}}\n    case 1n+vp:\n      Paid{1n+vp, Con{0n, t}}"),
        ("collect-double-payout", "CollectReward credits twice the deposited amount", "rewards.bend",
         "L.Bal.credit(acc, pay, amt), bt, sdp, st, mep}}",
         "L.Bal.credit(acc, pay, Nat.add(amt, amt)), bt, sdp, st, mep}}"),
        ("collect-wrong-account", "CollectReward credits account 0 instead of the claimant", "rewards.bend",
         "L.Bal.credit(acc, pay, amt), bt, sdp, st, mep}}",
         "L.Bal.credit(0n, pay, amt), bt, sdp, st, mep}}"),
        ("collect-drains-other-contract", "collecting Pillar rewards wipes Sentinel deposits", "rewards.bend",
         "    case Pillar{} Deposits{p, s, st}:\n      Deposits{xs, s, st}",
         "    case Pillar{} Deposits{p, s, st}:\n      Deposits{xs, Nil{}, st}"),
        ("settle-pillar-not-due", "Pillar contract settles an epoch even when none is due", "rewards.bend",
         "      +n = Settle.count(sdp, mep, pe, ce)\n      +res = Settle.pillar_loop(n,",
         "      +n = {1n+Settle.count(sdp, mep, pe, ce) : Nat}\n      +res = Settle.pillar_loop(n,"),
        ("settle-sentinel-not-due", "Sentinel contract settles an epoch even when none is due", "rewards.bend",
         "      +n = Settle.count(sdp, mep, se, ce)\n      +res = Settle.pool_loop(Sentinel{}, n,",
         "      +n = {1n+Settle.count(sdp, mep, se, ce) : Nat}\n      +res = Settle.pool_loop(Sentinel{}, n,"),
        ("settle-stake-not-due", "Stake contract settles an epoch even when none is due", "rewards.bend",
         "      +n = Settle.count(sdp, mep, ste, ce)\n      +res = Settle.pool_loop(Stake{}, n,",
         "      +n = {1n+Settle.count(sdp, mep, ste, ce) : Nat}\n      +res = Settle.pool_loop(Stake{}, n,"),
        ("settle-ignores-spork-cap", "post-spork Settle ignores max_ep_per_call cap", "rewards.bend",
         "  Bool.pick(Nat, spork_dp, Nat.min(due, max_ep), due)",
         "  due"),
        ("pillar-ratchet-stuck", "settling a Pillar epoch does not advance pillar_ep", "rewards.bend",
         "Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, spork_terms, terms, bb, db, pdeps1,",
         "Settle.pillar_loop(np, ep, es, snaps, fb_dels, fb_znn, spork_terms, terms, bb, db, pdeps1,"),
        ("revoke-by-anyone", "any account can revoke another owner's entity", "rewards.bend",
         "      +ok = Bool.and(Nat.is_eq(caller, owner), active)\n      Ent.pick(Nat.is_eq(id, want), Ent.here(ok, Entity{id, role, owner, False{}, Some{cur_epoch},",
         "      +ok = active\n      Ent.pick(Nat.is_eq(id, want), Ent.here(ok, Entity{id, role, owner, False{}, Some{cur_epoch},"),
        ("revoke-twice-allowed", "an already-revoked entity can be revoked again", "rewards.bend",
         "      +ok = Bool.and(Nat.is_eq(caller, owner), active)\n      Ent.pick(Nat.is_eq(id, want), Ent.here(ok, Entity{id, role, owner, False{}, Some{cur_epoch},",
         "      +ok = Nat.is_eq(caller, owner)\n      Ent.pick(Nat.is_eq(id, want), Ent.here(ok, Entity{id, role, owner, False{}, Some{cur_epoch},"),
        ("revoke-keeps-active", "revoking an entity leaves its active flag True", "rewards.bend",
         "Ent.here(ok, Entity{id, role, owner, False{}, Some{cur_epoch},",
         "Ent.here(ok, Entity{id, role, owner, True{}, Some{cur_epoch},"),
        ("settle-uses-live-dels", "SettlePillar uses live delegations instead of the closed epoch snapshot", "rewards.bend",
         "      +snap = Snaps.get(ep, snaps, fb_dels, fb_znn)",
         "      +snap = {EpochSnap{ep, fb_dels, fb_znn} : EpochSnap}"),
        ("terms-spork-ignored", "Terms.resolve ignores EpochRewardTermsSpork and always uses live pillar percentages", "rewards.bend",
         "    case True{}:\n      Terms.unwrap(Terms.scan(ts, want, ep, NoBest{}), live_gb, live_gd)",
         "    case True{}:\n      SplitPct{live_gb, live_gd}"),
        ("terms-schedule-immediate", "UpdatePillar schedules new reward terms at cur_epoch instead of cur_epoch + 1", "rewards.bend",
         "      Terms.upsert(ts1, id, 1n+ce, new_gb, new_gd)",
         "      Terms.upsert(ts1, id, ce, new_gb, new_gd)"),
        ("pillar-ignores-produced-ratio", "Pillar DelegationReward ignores the produced/expected momentum factor", "rewards.bend",
         "      Nat.div(Nat.div(Nat.mul(Nat.mul(budget, produced), w), 1n+ep), 1n+wp)",
         "      Nat.div(Nat.mul(budget, w), 1n+wp)"),
    ],
    "arith_abi": [
        ("floor-div-uses-trunc", "signed floor_div truncates toward zero instead of flooring toward -infinity", "arith_abi.bend",
         "def SInt.floor_div.neg(+q: Nat, +r: Nat) -> SInt:\n  match r:\n    case 0n:\n      SInt.norm(Neg{}, q)\n    case 1n+rp:\n      SInt{Neg{}, 1n+q}",
         "def SInt.floor_div.neg(+q: Nat, +r: Nat) -> SInt:\n  match r:\n    case 0n:\n      SInt.norm(Neg{}, q)\n    case 1n+rp:\n      SInt.norm(Neg{}, q)"),
        ("floor-rem-uses-raw-mod", "signed floor_rem returns raw magnitude remainder instead of base - rem", "arith_abi.bend",
         "def SInt.floor_rem.neg(+b: Nat, +r: Nat) -> Nat:\n  match r:\n    case 0n:\n      0n\n    case 1n+rp:\n      Nat.sub(b, 1n+rp)",
         "def SInt.floor_rem.neg(+b: Nat, +r: Nat) -> Nat:\n  match r:\n    case 0n:\n      0n\n    case 1n+rp:\n      1n+rp"),
        ("dp-next-price-uses-quo", "dp::next_resource_price uses trunc_div instead of floor_div on negative delta", "arith_abi.bend",
         "  +q1 = SInt.floor_div(num, target)\n  SInt.floor_div(q1, denom)",
         "  +q1 = SInt.floor_div(num, target)\n  SInt.trunc_div(q1, denom)"),
        ("wrap-mod-drops-reduce", "wrap_mod returns unreduced value instead of reducing modulo base", "arith_abi.bend",
         "def Wrap.mod(+x: Nat, +base: Nat) -> Nat:\n  match base:\n    case 0n:\n      0n\n    case 1n+bp:\n      Nat.mod(x, 1n+bp)",
         "def Wrap.mod(+x: Nat, +base: Nat) -> Nat:\n  match base:\n    case 0n:\n      0n\n    case 1n+bp:\n      x"),
        ("pow-legacy-uses-unsigned", "pow_target_legacy uses unsigned division instead of signed int64 wrap at half", "arith_abi.bend",
         "      Bool.pick(Nat, Nat.is_lt(1n+dp, space), Pow.target_legacy.nz(space, half, 1n+dp), 0n)",
         "      Pow.target_unsigned(space, 1n+dp)"),
        ("bech32-pad-false", "Bech32 decode_payload uses pad=False instead of Go pad=True", "arith_abi.bend",
         "  Bech32.check_payload_len(Bech32.convert_5to8(xs, True{}), want_bytes)",
         "  Bech32.check_payload_len(Bech32.convert_5to8(xs, False{}), want_bytes)"),
        ("bech32-final-pad-no-shift", "convert_5to8 omits left shift by (8 - bits) when padding trailing bits", "arith_abi.bend",
         "      Some{[Nat.mul(acc, Nat.pow(2n, Nat.sub(8n, 1n+bp)))]}",
         "      Some{[acc]}"),
        ("abi-alias-ignores-decoded", "Issue #269 aliasing check compares elem_len against total_len instead of total_len - decoded", "arith_abi.bend",
         "      +ok_budget = Nat.is_le(len, Nat.sub(total_len, decoded))",
         "      +ok_budget = Nat.is_le(len, total_len)"),
        ("abi-alias-drops-accumulate", "Issue #269 aliasing loop forgets to add elem_len to decoded", "arith_abi.bend",
         "      Abi.unpack_dyn_step(Bool.and(ok_bounds, ok_budget), Nat.add(decoded, len), 1n+count,",
         "      Abi.unpack_dyn_step(Bool.and(ok_bounds, ok_budget), decoded, 1n+count,"),
        ("pr339-trailing-before-spork", "PR #339 returns ErrTrailingBytes even before DynamicPlasmaSpork is enforced", "arith_abi.bend",
         "def Abi.check_repack(+dp_enforced: Bool, +data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:\n  match dp_enforced:\n    case False{}:\n      Abi.validate_send(data, unpacked)",
         "def Abi.check_repack(+dp_enforced: Bool, +data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:\n  match dp_enforced:\n    case False{}:\n      Abi.check_trailing.len(Nat.is_le(List.len(data), 4n), data, unpacked)"),
        ("pr339-noncanon-returns-trailing", "PR #339 returns ErrTrailingBytes on equal-length non-canonical padding instead of ErrHashInvalid", "arith_abi.bend",
         "  Bool.pick(RepackOutcome, Nat.is_ne(List.len(repacked), List.len(data)), ErrTrailingBytes{}, Abi.validate_send(data, Some{repacked}))",
         "  Bool.pick(RepackOutcome, Bool.not(Bytes.is_eq(repacked, data)), ErrTrailingBytes{}, Abi.validate_send(data, Some{repacked}))"),
        ("pr339-failed-unpack-trailing", "PR #339 returns ErrTrailingBytes on failed unpack instead of deferring to ValidateSendBlock", "arith_abi.bend",
         "def Abi.check_trailing.unpack(+data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:\n  match unpacked:\n    case None{}:\n      Abi.validate_send(data, None{})",
         "def Abi.check_trailing.unpack(+data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:\n  match unpacked:\n    case None{}:\n      ErrTrailingBytes{}"),
    ],
    "storage_overlay": [
        ("overlay-reset-without-save-unwinds", "Overlay.reset unwinds to 0 when saved_cp is None instead of being a no-op", "storage_overlay.bend",
         "def Overlay.reset(+ov: Overlay) -> Overlay:\n  match ov:\n    case Overlay{es, u, None{}}:\n      Overlay{es, u, None{}}",
         "def Overlay.reset(+ov: Overlay) -> Overlay:\n  match ov:\n    case Overlay{es, u, None{}}:\n      Overlay.unwind(u, es, 0n)"),
        ("overlay-done-keeps-savepoint", "Overlay.done keeps saved_cp instead of clearing it to None", "storage_overlay.bend",
         "def Overlay.done(+ov: Overlay) -> Overlay:\n  match ov:\n    case Overlay{es, u, cp}:\n      Overlay{es, u, None{}}",
         "def Overlay.done(+ov: Overlay) -> Overlay:\n  match ov:\n    case Overlay{es, u, cp}:\n      Overlay{es, u, cp}"),
        ("overlay-get-untouched-returns-none", "Overlay.get_slot returns None on Untouched instead of falling through to base", "storage_overlay.bend",
         "def Overlay.get_slot(+s: Slot, +fallback: Maybe<&2, Nat>) -> Maybe<&2, Nat>:\n  match s:\n    case Untouched{}:\n      fallback",
         "def Overlay.get_slot(+s: Slot, +fallback: Maybe<&2, Nat>) -> Maybe<&2, Nat>:\n  match s:\n    case Untouched{}:\n      None{}"),
        ("overlay-rollback-leaves-tombstone", "Overlay.restore_slot writes Touched Deleted tombstone on rollback to Untouched", "storage_overlay.bend",
         "def Overlay.restore_slot(+es: +List<OvEntry>, +k: Nat, +prev: Slot) -> +List<OvEntry>:\n  match prev:\n    case Untouched{}:\n      Overlay.set_slot(es, k, Untouched{})",
         "def Overlay.restore_slot(+es: +List<OvEntry>, +k: Nat, +prev: Slot) -> +List<OvEntry>:\n  match prev:\n    case Untouched{}:\n      Overlay.set_slot(es, k, Touched{Deleted{}})"),
        ("overlay-delete-sets-untouched", "Overlay.delete sets slot to Untouched instead of explicit Touched Deleted tombstone", "storage_overlay.bend",
         "def Overlay.delete(+ov: Overlay, +k: Nat) -> Overlay:\n  match ov:\n    case Overlay{es, u, cp}:\n      +prev = Overlay.slot_of(es, k)\n      Overlay{Overlay.set_slot(es, k, Touched{Deleted{}}), Con{UndoEntry{k, prev}, u}, cp}",
         "def Overlay.delete(+ov: Overlay, +k: Nat) -> Overlay:\n  match ov:\n    case Overlay{es, u, cp}:\n      +prev = Overlay.slot_of(es, k)\n      Overlay{Overlay.set_slot(es, k, Untouched{}), Con{UndoEntry{k, prev}, u}, cp}"),
        ("patch-insert-unsorted", "Patch.insert_sorted prepends greater keys instead of inserting in ascending key order", "storage_overlay.bend",
         "    case EQ{}:\n      Con{PatchItem{k, op}, t}\n    case GT{}:\n      Con{PatchItem{hk, hop}, rec}",
         "    case EQ{}:\n      Con{PatchItem{k, op}, t}\n    case GT{}:\n      Con{PatchItem{k, op}, Con{PatchItem{hk, hop}, t}}"),
        ("patch-insert-duplicates-key", "Patch.insert_sorted keeps duplicate key on EQ instead of replacing existing entry", "storage_overlay.bend",
         "    case LT{}:\n      Con{PatchItem{k, op}, Con{PatchItem{hk, hop}, t}}\n    case EQ{}:\n      Con{PatchItem{k, op}, t}",
         "    case LT{}:\n      Con{PatchItem{k, op}, Con{PatchItem{hk, hop}, t}}\n    case EQ{}:\n      Con{PatchItem{k, op}, Con{PatchItem{hk, hop}, t}}"),
        ("batch-read-skips-staging", "Batch.read_staged skips B_staging and reads directly from B_frozen over base", "storage_overlay.bend",
         "def Batch.read_staged(+staging: +List<PatchItem>, +frozen: +List<PatchItem>, +base: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:\n  +from_frozen = Patch.read_over(frozen, KvMap.get(base, k), k)\n  Patch.read_over(staging, from_frozen, k)",
         "def Batch.read_staged(+staging: +List<PatchItem>, +frozen: +List<PatchItem>, +base: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:\n  Patch.read_over(frozen, KvMap.get(base, k), k)"),
        ("batch-read-skips-frozen", "Batch.read_staged skips B_frozen and reads B_staging directly over base", "storage_overlay.bend",
         "def Batch.read_staged(+staging: +List<PatchItem>, +frozen: +List<PatchItem>, +base: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:\n  +from_frozen = Patch.read_over(frozen, KvMap.get(base, k), k)\n  Patch.read_over(staging, from_frozen, k)",
         "def Batch.read_staged(+staging: +List<PatchItem>, +frozen: +List<PatchItem>, +base: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:\n  Patch.read_over(staging, KvMap.get(base, k), k)"),
        ("rb-synth-always-deletes", "Patch.synth_rb_entry emits PatchDel instead of restoring prior Some value", "storage_overlay.bend",
         "def Patch.synth_rb_entry(+k: Nat, +prior: Maybe<&2, Nat>) -> PatchItem:\n  match prior:\n    case None{}:\n      PatchItem{k, PatchDel{}}\n    case Some{old_v}:\n      PatchItem{k, PatchPut{old_v}}",
         "def Patch.synth_rb_entry(+k: Nat, +prior: Maybe<&2, Nat>) -> PatchItem:\n  match prior:\n    case None{}:\n      PatchItem{k, PatchDel{}}\n    case Some{old_v}:\n      PatchItem{k, PatchDel{}}"),
        ("hot-cache-accepts-stale-prefetch", "Shard.prefetch_fill accepts stale snap_tx_id != committed_tx_id", "storage_overlay.bend",
         "def Shard.prefetch_fill(+sh: Shard, +snap_tx_id: Nat, +k: Nat, +val: CachedVal) -> Shard:\n  match sh:\n    case Shard{tx, es}:\n      Bool.pick(Shard, Nat.is_eq(snap_tx_id, tx), Shard{tx, CacheEntries.set(es, k, val)}, Shard{tx, es})",
         "def Shard.prefetch_fill(+sh: Shard, +snap_tx_id: Nat, +k: Nat, +val: CachedVal) -> Shard:\n  match sh:\n    case Shard{tx, es}:\n      Shard{tx, CacheEntries.set(es, k, val)}"),
        ("hot-cache-reader-ignores-tx-id", "Shard.read_for_tx serves entries even when shard committed_tx_id != reader_tx_id", "storage_overlay.bend",
         "def Shard.read_for_tx(+sh: Shard, +reader_tx_id: Nat, +k: Nat) -> Maybe<&2, CachedVal>:\n  match sh:\n    case Shard{tx, es}:\n      Bool.pick(Maybe<&2, CachedVal>, Nat.is_eq(tx, reader_tx_id), CacheEntries.get(es, k), None{})",
         "def Shard.read_for_tx(+sh: Shard, +reader_tx_id: Nat, +k: Nat) -> Maybe<&2, CachedVal>:\n  match sh:\n    case Shard{tx, es}:\n      CacheEntries.get(es, k)"),
        ("hot-cache-pop-reuses-old-tx-id", "HotCache.next_tx_id reuses cur_tx on pop instead of advancing monotonically", "storage_overlay.bend",
         "def HotCache.next_tx_id(+cur_tx: Nat, +is_pop: Bool) -> Nat:\n  match is_pop:\n    case False{}:\n      1n+cur_tx\n    case True{}:\n      1n+cur_tx",
         "def HotCache.next_tx_id(+cur_tx: Nat, +is_pop: Bool) -> Nat:\n  match is_pop:\n    case False{}:\n      1n+cur_tx\n    case True{}:\n      cur_tx"),
        ("chain-cache-delete-phys-instead-of-empty", "ChainCache.write_empty physically deletes instead of writing [0x01] CacheEmpty shadow", "storage_overlay.bend",
         "def ChainCache.write_empty(+rs: +List<CacheRow>, +h: Nat) -> +List<CacheRow>:\n  ChainCache.upsert(rs, h, CacheEmpty{})",
         "def ChainCache.write_empty(+rs: +List<CacheRow>, +h: Nat) -> +List<CacheRow>:\n  ChainCache.phys_delete(rs, h)"),
        ("chain-cache-prune-drops-baseline", "ChainCache.prune drops the highest baseline row <= ack_h", "storage_overlay.bend",
         "def ChainCache.cons_opt(+m: Maybe<&2, CacheRow>, +t: +List<CacheRow>) -> +List<CacheRow>:\n  match m:\n    case None{}:\n      t\n    case Some{r}:\n      Con{r, t}",
         "def ChainCache.cons_opt(+m: Maybe<&2, CacheRow>, +t: +List<CacheRow>) -> +List<CacheRow>:\n  match m:\n    case None{}:\n      t\n    case Some{r}:\n      t"),
        ("chain-cache-prune-keeps-expired", "ChainCache.prune retains strictly expired rows below baseline_h instead of evicting them", "storage_overlay.bend",
         "    case Con{CacheRow{rh, rc}, t}:\n      Bool.pick(+List<CacheRow>, Nat.is_le(rh, ack_h), ChainCache.prune_go(t, ack_h, Some{CacheRow{rh, rc}}), ChainCache.cons_opt(base, Con{CacheRow{rh, rc}, t}))",
         "    case Con{CacheRow{rh, rc}, t}:\n      Bool.pick(+List<CacheRow>, Nat.is_le(rh, ack_h), Con{CacheRow{rh, rc}, ChainCache.prune_go(t, ack_h, None{})}, ChainCache.cons_opt(base, Con{CacheRow{rh, rc}, t}))"),
    ],
    "pool_recency": [
        ("priority-tie-uses-le", "Pool.higher_priority accepts equal hash on tie instead of strictly smaller hash", "pool_recency.bend",
         "def Pool.higher_priority.cmp(+c: Cmp, +a_hash: Nat, +b_hash: Nat) -> Bool:\n  match c:\n    case GT{}:\n      True{}\n    case LT{}:\n      False{}\n    case EQ{}:\n      Nat.is_lt(a_hash, b_hash)",
         "def Pool.higher_priority.cmp(+c: Cmp, +a_hash: Nat, +b_hash: Nat) -> Bool:\n  match c:\n    case GT{}:\n      True{}\n    case LT{}:\n      False{}\n    case EQ{}:\n      Nat.is_le(a_hash, b_hash)"),
        ("priority-tie-reverses-hash", "Pool.higher_priority breaks plasma ties by larger hash instead of smaller hash", "pool_recency.bend",
         "def Pool.higher_priority.cmp(+c: Cmp, +a_hash: Nat, +b_hash: Nat) -> Bool:\n  match c:\n    case GT{}:\n      True{}\n    case LT{}:\n      False{}\n    case EQ{}:\n      Nat.is_lt(a_hash, b_hash)",
         "def Pool.higher_priority.cmp(+c: Cmp, +a_hash: Nat, +b_hash: Nat) -> Bool:\n  match c:\n    case GT{}:\n      True{}\n    case LT{}:\n      False{}\n    case EQ{}:\n      Nat.is_gt(a_hash, b_hash)"),
        ("priority-uses-first-not-head", "Pool.priority_ok compares Batch.first(cand) instead of Batch.head(cand) against competitor", "pool_recency.bend",
         "def Pool.priority_ok(+cand: PoolBatch, +comp: PoolBatch, +force: Bool) -> Bool:\n  match force:\n    case True{}:\n      True{}\n    case False{}:\n      Pool.priority_ok.roots(Batch.head(cand), Batch.first(comp))",
         "def Pool.priority_ok(+cand: PoolBatch, +comp: PoolBatch, +force: Bool) -> Bool:\n  match force:\n    case True{}:\n      True{}\n    case False{}:\n      Pool.priority_ok.roots(Batch.first(cand), Batch.first(comp))"),
        ("replace-keeps-old-batch", "AcctPool.insert_replace appends onto old batches instead of dropping competitor and descendants", "pool_recency.bend",
         "        Bool.pick(PoolStepOut, noop, PoolOk{orig}, AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)),\n        Bool.pick(PoolStepOut, prio, AcctPool.try_push(orig, sh, sb, kept, b), PoolRefused{orig}))",
         "        Bool.pick(PoolStepOut, noop, PoolOk{orig}, AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)),\n        Bool.pick(PoolStepOut, prio, AcctPool.try_push(orig, sh, sb, bs, b), PoolRefused{orig}))"),
        ("insert-skips-balance-check", "AcctPool.try_push skips stable_bal overspend check allowing pending double-spend", "pool_recency.bend",
         "def AcctPool.try_push(+orig: AcctPool, +sh: Nat, +sb: Nat, +kept: +List<PoolBatch>, +b: PoolBatch) -> PoolStepOut:\n  +new_spend = Nat.add(Batch.spend(b), Batches.spend(kept))\n  +fits = Nat.is_le(new_spend, sb)\n  Bool.pick(PoolStepOut, fits, PoolOk{AcctPool{sh, sb, Con{b, kept}}}, PoolRefused{orig})",
         "def AcctPool.try_push(+orig: AcctPool, +sh: Nat, +sb: Nat, +kept: +List<PoolBatch>, +b: PoolBatch) -> PoolStepOut:\n  PoolOk{AcctPool{sh, sb, Con{b, kept}}}"),
        ("insert-allows-below-stable", "AcctPool.insert_valid drops prev_h < stable_h barrier allowing inserts below confirmed frontier", "pool_recency.bend",
         "  +fh = Batches.frontier_h(bs, sh)\n  +ph = Batch.prev_h(b)\n  +too_old = Nat.is_lt(ph, sh)\n  +is_ff = Nat.is_eq(ph, fh)\n  Bool.pick(PoolStepOut, too_old, PoolRefused{ap}, Bool.pick(PoolStepOut, is_ff, AcctPool.try_push(ap, sh, sb, bs, b), AcctPool.insert_replace(ap, sh, sb, bs, b, force, Batches.split_at(bs, ph))))",
         "  +fh = Batches.frontier_h(bs, sh)\n  +ph = Batch.prev_h(b)\n  +is_ff = Nat.is_eq(ph, fh)\n  Bool.pick(PoolStepOut, False{}, PoolRefused{ap}, Bool.pick(PoolStepOut, is_ff, AcctPool.try_push(ap, sh, sb, bs, b), AcctPool.insert_replace(ap, sh, sb, bs, b, force, Batches.split_at(bs, ph))))"),
        ("pop-drops-only-last-block", "AcctPool.pop removes only the last block instead of the entire atomic ContractReceive batch", "pool_recency.bend",
         "def AcctPool.pop(+ap: AcctPool) -> AcctPool:\n  match ap:\n    case AcctPool{sh, sb, Nil{}}:\n      AcctPool{sh, sb, Nil{}}\n    case AcctPool{sh, sb, Con{top, rest}}:\n      AcctPool{sh, sb, rest}",
         "def AcctPool.pop(+ap: AcctPool) -> AcctPool:\n  match ap:\n    case AcctPool{sh, sb, Nil{}}:\n      AcctPool{sh, sb, Nil{}}\n    case AcctPool{sh, sb, Con{top, rest}}:\n      AcctPool{sh, sb, Batches.drop_one_block_nonatomic(top, rest)}"),
        ("force-add-drops-later-pending", "AcctPool.insert_replace drops later pending batches on same-identifier force_add instead of keeping them", "pool_recency.bend",
         "      Bool.pick(PoolStepOut, is_same_id,\n        Bool.pick(PoolStepOut, noop, PoolOk{orig}, AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)),\n        Bool.pick(PoolStepOut, prio, AcctPool.try_push(orig, sh, sb, kept, b), PoolRefused{orig}))",
         "      Bool.pick(PoolStepOut, prio, AcctPool.try_push(orig, sh, sb, kept, b), PoolRefused{orig})"),
        ("insert-ignores-pending-descendant-dup", "AcctPool.insert_replace checks only batch heads skipping Batches.find_by_height duplicate-descendant no-op", "pool_recency.bend",
         "def AcctPool.insert_replace(+orig: AcctPool, +sh: Nat, +sb: Nat, +bs: +List<PoolBatch>, +b: PoolBatch, +force: Bool, +sp: SplitRes) -> PoolStepOut:\n  Bool.pick(PoolStepOut, AcctPool.is_pending_dup_noop(bs, b, force),\n    PoolOk{orig},\n    AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp))",
         "def AcctPool.insert_replace(+orig: AcctPool, +sh: Nat, +sb: Nat, +bs: +List<PoolBatch>, +b: PoolBatch, +force: Bool, +sp: SplitRes) -> PoolStepOut:\n  AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp)"),
        ("dup-check-compares-head-bytes-only", "AcctPool.match_is_dup_noop.head compares head bytes only ignoring modified descendant stored bytes on force_add", "pool_recency.bend",
         "def AcctPool.match_is_dup_noop.head(+cand: PoolBatch, +cand_head: PoolBlock, +existing_batch: PoolBatch, +existing_head: PoolBlock, +force: Bool) -> Bool:\n  +same_id = PoolBlock.same_id_blocks(cand_head, existing_head)\n  +same_rec = Blocks.equal_bytes(Batch.blocks_of(existing_batch), Batch.blocks_of(cand))\n  Bool.and(same_id, Bool.or(Bool.not(force), same_rec))",
         "def AcctPool.match_is_dup_noop.head(+cand: PoolBatch, +cand_head: PoolBlock, +existing_batch: PoolBatch, +existing_head: PoolBlock, +force: Bool) -> Bool:\n  +same_id = PoolBlock.same_id_blocks(cand_head, existing_head)\n  +same_rec = PoolBlock.equal_bytes(existing_head, cand_head)\n  Bool.and(same_id, Bool.or(Bool.not(force), same_rec))"),
        ("rebase-drops-valid-suffix", "AcctPool.rebase discards all uncommitted batches instead of preserving valid suffix", "pool_recency.bend",
         "def AcctPool.rebase(+ap: AcctPool, +new_sh: Nat, +new_sb: Nat, +mom_fh: Nat) -> AcctPool:\n  match ap:\n    case AcctPool{sh, sb, bs}:\n      +asc = Batches.rev(bs, Nil{})\n      +rem = Batches.drop_confirmed(asc, new_sh)\n      +kept = Batches.take_valid_suffix(rem, new_sh, new_sb, mom_fh, Nil{}, 0n)\n      AcctPool{new_sh, new_sb, kept}",
         "def AcctPool.rebase(+ap: AcctPool, +new_sh: Nat, +new_sb: Nat, +mom_fh: Nat) -> AcctPool:\n  match ap:\n    case AcctPool{sh, sb, bs}:\n      AcctPool{new_sh, new_sb, Nil{}}"),
        ("rebase-keeps-ack-above-frontier", "Batches.take_valid_suffix keeps batches whose blocks acknowledge above momentum frontier", "pool_recency.bend",
         "      +ack_ok = Batch.all_ack_le(b, mom_fh)\n      +next_spend = Nat.add(acc_spend, Batch.spend(b))\n      +bal_ok = Nat.is_le(next_spend, new_sb)\n      +keep = Bool.and(wf_b, Bool.and(contig, Bool.and(ack_ok, bal_ok)))",
         "      +next_spend = Nat.add(acc_spend, Batch.spend(b))\n      +bal_ok = Nat.is_le(next_spend, new_sb)\n      +keep = Bool.and(wf_b, Bool.and(contig, Bool.and(True{}, bal_ok)))"),
        ("ack-enforces-at-height-1", "AckReq.is_active ignores the height-1 genesis rule and enforces recency at height 1", "pool_recency.bend",
         "def AckReq.is_active(+cfg: AckConfig) -> Bool:\n  match cfg:\n    case AckConfig{HashHeight{_, ph}, dp_id, ss, _}:\n      Bool.and(Nat.is_gt(ph, 1n), Sporks.has_enforced(ss, dp_id, ph))",
         "def AckReq.is_active(+cfg: AckConfig) -> Bool:\n  match cfg:\n    case AckConfig{HashHeight{_, ph}, dp_id, ss, _}:\n      Sporks.has_enforced(ss, dp_id, ph)"),
        ("ack-checks-embedded", "AckReq.check drops embedded-address exemption and checks recency on contract blocks", "pool_recency.bend",
         "def AckReq.check(+cfg: AckConfig, +is_embedded: Bool, +ack: HashHeight) -> AckOutcome:\n  Bool.pick(AckOutcome, is_embedded, AckOk{},\n    Bool.pick(AckOutcome, AckReq.is_active(cfg), AckReq.check_user(cfg, ack), AckOk{}))",
         "def AckReq.check(+cfg: AckConfig, +is_embedded: Bool, +ack: HashHeight) -> AckOutcome:\n  Bool.pick(AckOutcome, AckReq.is_active(cfg), AckReq.check_user(cfg, ack), AckOk{})"),
        ("ack-allows-above-parent", "AckReq.check_user skips ack_h > parent_h check allowing non-canonical future acknowledgements", "pool_recency.bend",
         "  Bool.pick(AckOutcome, same_parent, AckOk{},\n    Bool.pick(AckOutcome, above_parent, ErrNotCanonical{},",
         "  Bool.pick(AckOutcome, same_parent, AckOk{},\n    Bool.pick(AckOutcome, False{}, ErrNotCanonical{},"),
        ("ack-skips-canonical-hash-check", "AckReq.check_user skips canonical hash match accepting non-canonical acknowledgements", "pool_recency.bend",
         "      Bool.pick(AckOutcome, canon_ok,\n        Bool.pick(AckOutcome, sporks_ok, AckOk{}, ErrStaleSpork{}),\n        ErrNotCanonical{})))",
         "      Bool.pick(AckOutcome, True{},\n        Bool.pick(AckOutcome, sporks_ok, AckOk{}, ErrStaleSpork{}),\n        ErrNotCanonical{})))"),
        ("ack-uses-enforcement-height-not-cache-active", "SporkRec.cache_active_at checks enforcement_h instead of cache_active_h missing delayed activation", "pool_recency.bend",
         "def SporkRec.cache_active_at(+s: SporkRec, +ack_h: Nat) -> Bool:\n  match s:\n    case SporkRec{_, act, enf_h, cache_h}:\n      Bool.and(Nat.is_gt(ack_h, 1n), Bool.and(act, Bool.and(Nat.is_le(cache_h, ack_h), Nat.is_le(enf_h, ack_h))))",
         "def SporkRec.cache_active_at(+s: SporkRec, +ack_h: Nat) -> Bool:\n  match s:\n    case SporkRec{_, act, enf_h, cache_h}:\n      Bool.and(Nat.is_gt(ack_h, 1n), Bool.and(act, Nat.is_le(enf_h, ack_h)))"),
        ("ack-height1-active", "SporkRec.cache_active_at omits ack_h > 1 height-1 cache rule treating height 1 as spork-active", "pool_recency.bend",
         "def SporkRec.cache_active_at(+s: SporkRec, +ack_h: Nat) -> Bool:\n  match s:\n    case SporkRec{_, act, enf_h, cache_h}:\n      Bool.and(Nat.is_gt(ack_h, 1n), Bool.and(act, Bool.and(Nat.is_le(cache_h, ack_h), Nat.is_le(enf_h, ack_h))))",
         "def SporkRec.cache_active_at(+s: SporkRec, +ack_h: Nat) -> Bool:\n  match s:\n    case SporkRec{_, act, enf_h, cache_h}:\n      Bool.and(act, Bool.and(Nat.is_le(cache_h, ack_h), Nat.is_le(enf_h, ack_h)))"),
        ("ack-filter-keeps-blocks-above-cut", "AckReq.keep_block drops only exact failing height leaking later blocks of the same account", "pool_recency.bend",
         "def AckReq.keep_block(+cut: Maybe<&2, Nat>, +h: Nat) -> Bool:\n  match cut:\n    case None{}:\n      True{}\n    case Some{ch}:\n      Nat.is_lt(h, ch)",
         "def AckReq.keep_block(+cut: Maybe<&2, Nat>, +h: Nat) -> Bool:\n  match cut:\n    case None{}:\n      True{}\n    case Some{ch}:\n      Bool.not(Nat.is_eq(h, ch))"),
        ("uncommitted-count-not-updated", "PoolSystem.insert leaves uncommitted_count stale instead of syncing with Mgrs.count_blocks", "pool_recency.bend",
         "def PoolSystem.insert(+ps: PoolSystem, +addr: Nat, +b: PoolBatch, +force: Bool) -> PoolSystem:\n  match ps:\n    case PoolSystem{st, ms, cnt, mfh}:\n      +cur = PoolSystem.lookup_or_stable(st, ms, addr)\n      +next = PoolStepOut.pool(AcctPool.insert(cur, b, force))\n      +ms2 = Mgrs.put_nonempty(ms, addr, next)\n      PoolSystem{st, ms2, Mgrs.count_blocks(ms2), mfh}",
         "def PoolSystem.insert(+ps: PoolSystem, +addr: Nat, +b: PoolBatch, +force: Bool) -> PoolSystem:\n  match ps:\n    case PoolSystem{st, ms, cnt, mfh}:\n      +cur = PoolSystem.lookup_or_stable(st, ms, addr)\n      +next = PoolStepOut.pool(AcctPool.insert(cur, b, force))\n      +ms2 = Mgrs.put_nonempty(ms, addr, next)\n      PoolSystem{st, ms2, cnt, mfh}"),
        ("ibd-fast-path-skips-stable-update", "PoolSystem.commit_momentum_fast.ibd skips applying momentum updates to stable state", "pool_recency.bend",
         "    case PoolSystem{st, ms, cnt, mfh} True{}:\n      +new_st = StableMap.apply_updates(ups, st)\n      PoolSystem{new_st, Nil{}, 0n, mom_h}",
         "    case PoolSystem{st, ms, cnt, mfh} True{}:\n      PoolSystem{st, Nil{}, 0n, mom_h}"),
        ("slow-failed-commit-skips-restore", "PoolSystem.commit_momentum_slow fails to restore snapshot on validation failure leaking pool writes", "pool_recency.bend",
         "    case PoolSystem{st, ms, cnt, mfh} False{}:\n      PoolSystem.restore_snapshot(PoolSystem.force_add_all(ups, PoolSystem{st, ms, cnt, mfh}), ms, cnt)",
         "    case PoolSystem{st, ms, cnt, mfh} False{}:\n      PoolSystem.force_add_all(ups, PoolSystem{st, ms, cnt, mfh})"),
        ("read-miss-allocates-empty-manager", "PoolSystem.read_account allocates an empty manager on read miss instead of leaving pool untouched", "pool_recency.bend",
         "    case None{} StableAcct{_, sh, shash, sb}:\n      ReadOutcome{ViewStable{sh, shash, sb}, ps}",
         "    case None{} StableAcct{_, sh, shash, sb}:\n      ReadOutcome{ViewStable{sh, shash, sb}, PoolSystem.alloc_empty_mgr(ps, addr, sh, sb)}"),
    ],
    "elections_index": [
        ("deleg-index-includes-revoked-pillar", "DelegIdx.apply_delta_mom inserts revoked pillars into active_pillars ignoring revoke_time != 0", "elections_index.bend",
         "      +next_ap = Bool.pick(+List<NatEntry>, Nat.is_eq(rev, 0n), NatMap.set(ap, n, prod), NatMap.del(ap, n))",
         "      +next_ap = NatMap.set(ap, n, prod)"),
        ("deleg-redelegate-forgets-old-weight", "DelegIdx.set_backer skips subtracting previous pillar weight on redelegation/undelegation", "elections_index.bend",
         "      +ws1 = DelegIdx.sub_old_backer(ws, prev_p, prev_b)",
         "      +ws1 = ws"),
        ("deleg-znn-updates-non-backer", "DelegIdx.apply_znn_set_go writes ZNN balance of a non-delegating address into scoped_znn", "elections_index.bend",
         "    case None{} DelegIdx{fh, ap, bp, sz, ws, undo}:\n      MomStep{DelegIdx{fh, ap, bp, sz, ws, undo}, pz1, ops}",
         "    case None{} DelegIdx{fh, ap, bp, sz, ws, undo}:\n      MomStep{DelegIdx{fh, ap, bp, NatMap.set(sz, addr, bal), ws, undo}, pz1, ops}"),
        ("deleg-same-mom-ignores-patch-znn", "DelegIdx.lookup_bal ignores in-momentum patch_znn causing same-momentum ZNN/delegate order dependence", "elections_index.bend",
         "def DelegIdx.lookup_bal(+patch_znn: +List<NatEntry>, +scoped_znn: +List<NatEntry>, +base_znn: +List<NatEntry>, +addr: Nat) -> Nat:\n  DelegIdx.lookup_bal_pick(NatMap.get(patch_znn, addr), DelegIdx.lookup_bal_after_patch(scoped_znn, base_znn, addr))",
         "def DelegIdx.lookup_bal(+patch_znn: +List<NatEntry>, +scoped_znn: +List<NatEntry>, +base_znn: +List<NatEntry>, +addr: Nat) -> Nat:\n  DelegIdx.lookup_bal_after_patch(scoped_znn, base_znn, addr)"),
        ("deleg-unwind-applies-forward-order", "DelegIdx.unwind_one applies UndoFrame ops in forward chronological order instead of reverse", "elections_index.bend",
         "    case DelegIdx{_, ap, bp, sz, ws, Con{UndoFrame{_, prev_h, ops}, rest}}:\n      DelegIdx.apply_undo_ops(ops, DelegIdx{prev_h, ap, bp, sz, ws, rest})",
         "    case DelegIdx{_, ap, bp, sz, ws, Con{UndoFrame{_, prev_h, ops}, rest}}:\n      DelegIdx.apply_undo_ops(UndoOps.rev(ops), DelegIdx{prev_h, ap, bp, sz, ws, rest})"),
        ("sort-pd-tie-breaks-descending-name", "PillarDeleg.less breaks equal-weight ties by descending name instead of ascending name", "elections_index.bend",
         "      Bool.or(Nat.is_gt(wa, wb), Bool.and(Nat.is_eq(wa, wb), Nat.is_lt(na, nb)))",
         "      Bool.or(Nat.is_gt(wa, wb), Bool.and(Nat.is_eq(wa, wb), Nat.is_gt(na, nb)))"),
        ("select-producers-empty-returns-ok", "Election.select_producers returns ElectOk on empty delegations instead of ErrNoActivePillars", "elections_index.bend",
         "def Election.select_producers(+delegs: +List<PillarDeleg>, +node_count: Nat, +rand_count: Nat, +seed: Nat) -> ElectionOut:\n  match delegs:\n    case Nil{}:\n      ErrNoActivePillars{}",
         "def Election.select_producers(+delegs: +List<PillarDeleg>, +node_count: Nat, +rand_count: Nat, +seed: Nat) -> ElectionOut:\n  match delegs:\n    case Nil{}:\n      ElectOk{Nil{}, 0n}"),
        ("perm-skips-i0-rng-draw", "Rng.perm skips the i=0 Intn(1) PRNG draw breaking GoRandV1 stream parity", "elections_index.bend",
         "    case 1n+np:\n      Rng.perm_go(1n+np, r, 0n, Nil{})",
         "    case 1n+np:\n      Rng.perm_go(np, r, 1n, [0n])"),
        ("election-skips-group-a-sort", "Election.filter_random skips sorting groupA breaking small-group sort-invariance (Go election_algorithm.go:105)", "elections_index.bend",
         "  +ga_sorted = SortPD.sort(ga)",
         "  +ga_sorted = ga"),
        ("election-skips-round-reseed", "Election.small_step reuses running RNG instead of re-seeding from seed each round (Go election_algorithm.go:113)", "elections_index.bend",
         "      +po = Rng.perm(Rng.init(seed), SortPD.len(ga))",
         "      +po = Rng.perm(r, SortPD.len(ga))"),
        ("filter-random-allows-duplicate-from-group-a", "Election.filter_random_full appends all of groupA instead of unselected groupA allowing duplicate producers", "elections_index.bend",
         "  +gb_ext = PDList.append(gb, ga_unselected)",
         "  +gb_ext = PDList.append(gb, ga)"),
        ("point-left-append-skips-end-hash-check", "Point.left_append skips left.end_hash == right.prev_hash check allowing torn reorg merges (B11 #6)", "elections_index.bend",
         "      +merged = Point.mk_ok(Point{l_prev, r_end, Nat.add(r_w, l_w), Nat.add(r_exp, l_exp), Nat.add(r_fac, l_fac)})\n      Bool.pick(PointOut, Nat.is_eq(l_end, r_prev), merged, ErrEndHashMismatch{})",
         "      +merged = Point.mk_ok(Point{l_prev, r_end, Nat.add(r_w, l_w), Nat.add(r_exp, l_exp), Nat.add(r_fac, l_fac)})\n      merged"),
        ("point-cache-serves-stale-end-hash", "PointsCache.resolve_finished_hit serves cached point without validating cached.end_hash == canon_end_hash", "elections_index.bend",
         "def PointsCache.resolve_finished_hit(+cache: +List<PointEntry>, +tick: Nat, +cached: Point, +canon_end_hash: Nat, +fresh: Point) -> ResolveOut:\n  Bool.pick(ResolveOut, Nat.is_eq(Point.end_hash_of(cached), canon_end_hash),\n    ResolveOut{cached, cache, True{}},\n    ResolveOut{fresh, PointMap.set(cache, tick, fresh), False{}})",
         "def PointsCache.resolve_finished_hit(+cache: +List<PointEntry>, +tick: Nat, +cached: Point, +canon_end_hash: Nat, +fresh: Point) -> ResolveOut:\n  ResolveOut{cached, cache, True{}}"),
        ("epoch-cache-stores-non-canonical-epoch", "EpochCache.store_if_canonical ignores is_canonical allowing forked/orphaned epochs to poison epoch_proof_cache", "elections_index.bend",
         "def EpochCache.store_if_canonical(+ec: EpochCache, +epoch: Nat, +proof_hash: Nat, +is_finalized: Bool, +is_canonical: Bool, +delegs: +List<PillarDeleg>) -> EpochCache:\n  match ec:\n    case EpochCache{entries}:\n      Bool.pick(EpochCache, Bool.and(is_finalized, is_canonical),\n        EpochCache{EpochMap.set(entries, epoch, proof_hash, delegs)},\n        EpochCache{entries})",
         "def EpochCache.store_if_canonical(+ec: EpochCache, +epoch: Nat, +proof_hash: Nat, +is_finalized: Bool, +is_canonical: Bool, +delegs: +List<PillarDeleg>) -> EpochCache:\n  match ec:\n    case EpochCache{entries}:\n      Bool.pick(EpochCache, is_finalized,\n        EpochCache{EpochMap.set(entries, epoch, proof_hash, delegs)},\n        EpochCache{entries})"),
        ("reorg-cap-uses-ge-30-instead-of-gt-30", "Reorg.check_depth rejects exact depth == 30 using >= 30 instead of Go chain_bridge.go:483 > 30", "elections_index.bend",
         "def Reorg.check_depth(+frontier: Nat, +target: Nat) -> ReorgOutcome:\n  Bool.pick(ReorgOutcome, Nat.is_gt(target, frontier),\n    ErrAboveFrontier{},\n    Bool.pick(ReorgOutcome, Nat.is_gt(Nat.sub(frontier, target), 30n),\n      ErrTooDeep{},\n      ReorgOk{}))",
         "def Reorg.check_depth(+frontier: Nat, +target: Nat) -> ReorgOutcome:\n  Bool.pick(ReorgOutcome, Nat.is_gt(target, frontier),\n    ErrAboveFrontier{},\n    Bool.pick(ReorgOutcome, Nat.is_ge(Nat.sub(frontier, target), 30n),\n      ErrTooDeep{},\n      ReorgOk{}))"),
        ("finality-watermark-ignores-floor", "Reorg.check ignores FinalityWatermark floor allowing reorgs below finalized height", "elections_index.bend",
         "def Reorg.check(+frontier: Nat, +target: Nat, +finalized: Nat) -> ReorgOutcome:\n  Bool.pick(ReorgOutcome, Nat.is_lt(target, finalized),\n    ErrFinalized{},\n    Reorg.check_depth(frontier, target))",
         "def Reorg.check(+frontier: Nat, +target: Nat, +finalized: Nat) -> ReorgOutcome:\n  Reorg.check_depth(frontier, target)"),
        ("finality-watermark-allows-regression", "Watermark.advance overwrites current watermark directly allowing downward regression", "elections_index.bend",
         "def Watermark.advance(+cur: Nat, +h: Nat) -> Nat:\n  Bool.pick(Nat, Nat.is_ge(h, cur), h, cur)",
         "def Watermark.advance(+cur: Nat, +h: Nat) -> Nat:\n  h"),
    ],
    "bridge_swap": [
        # D1: Guardian nomination & emergency administrator majority (3)
        ("guardian-skips-post-dp-dup-check", "Guardian.nominate_valid omits post-DP uniqueness check allowing duplicate guardians", "bridge_swap.bend",
         "      Bool.and(base_ok, Bool.and(Nat.is_le(NatList.len(addrs), 30n), NatList.unique(addrs)))",
         "      Bool.and(base_ok, Nat.is_le(NatList.len(addrs), 30n))"),
        ("guardian-uses-ge-half-instead-of-gt", "Guardian.majority accepts votes >= threshold instead of strict votes > threshold", "bridge_swap.bend",
         "def Guardian.majority(+votes: Nat, +n: Nat, +dp_active: Bool) -> Bool:\n  Nat.is_gt(votes, Guardian.threshold(n, dp_active))",
         "def Guardian.majority(+votes: Nat, +n: Nat, +dp_active: Bool) -> Bool:\n  Nat.is_ge(votes, Guardian.threshold(n, dp_active))"),
        ("guardian-post-dp-truncates-u8", "Guardian.threshold truncates post-DP len/2 mod 256 allowing uint8 wraparound", "bridge_swap.bend",
         "def Guardian.threshold(+n: Nat, +dp_active: Bool) -> Nat:\n  match dp_active:\n    case False{}:\n      Nat.mod(Nat.div(n, 2n), 256n)\n    case True{}:\n      Nat.div(n, 2n)",
         "def Guardian.threshold(+n: Nat, +dp_active: Bool) -> Nat:\n  match dp_active:\n    case False{}:\n      Nat.mod(Nat.div(n, 2n), 256n)\n    case True{}:\n      Nat.mod(Nat.div(n, 2n), 256n)"),
        # D2: TimeChallenge & Halt/Unhalt/Emergency (3)
        ("time-challenge-allows-eq-delay", "TimeChallenge.step completes on now >= start + delay instead of strict now > start + delay", "bridge_swap.bend",
         "      TimeChallenge.step.due(Nat.is_gt(now, Nat.add(start, delay)))",
         "      TimeChallenge.step.due(Nat.is_ge(now, Nat.add(start, delay)))"),
        ("unhalt-window-allows-eq-boundary", "Bridge.is_halted uses strict > instead of >= allowing actions at exact unhalted_at + unhalt_dur", "bridge_swap.bend",
         "      Bool.or(halted, Nat.is_ge(Nat.add(unhalted_at, unhalt_dur), now))",
         "      Bool.or(halted, Nat.is_gt(Nat.add(unhalted_at, unhalt_dur), now))"),
        ("halt-tss-skips-nonce-increment", "Bridge.halt non-admin TSS branch skips incrementing tss_nonce allowing halt signature replay", "bridge_swap.bend",
         "          HaltOk{BridgeSec{admin, guardians_ok, True{}, unhalted_at, unhalt_dur, allow_keygen, tss_set, 1n+tss_nonce, orch_ok}}",
         "          HaltOk{BridgeSec{admin, guardians_ok, True{}, unhalted_at, unhalt_dur, allow_keygen, tss_set, tss_nonce, orch_ok}}"),
        # D3: PR #347 TSS key rotation & send rules (3)
        ("tss-skips-post-dp-left-pad-32", "Tss.decomp_len strips leading zeros post-DP instead of PR #347 65B LeftPad32", "bridge_swap.bend",
         "def Tss.decomp_len(+lead_zeros: Nat, +dp_active: Bool) -> Nat:\n  match dp_active:\n    case True{}:\n      65n\n    case False{}:\n      Nat.sub(65n, lead_zeros)",
         "def Tss.decomp_len(+lead_zeros: Nat, +dp_active: Bool) -> Nat:\n  match dp_active:\n    case True{}:\n      Nat.sub(65n, lead_zeros)\n    case False{}:\n      Nat.sub(65n, lead_zeros)"),
        ("tss-skips-new-key-sig-check", "Tss.rotate_non_admin ignores new_sig_ok allowing rotation without new-key proof of possession", "bridge_swap.bend",
         "          Tss.rotate_non_admin.sigs(\n            Bool.and(old_sig_ok, new_sig_ok),",
         "          Tss.rotate_non_admin.sigs(\n            old_sig_ok,"),
        ("tss-accepts-off-curve-in-receive", "Tss.rotate skips on-curve check pre-DP in receive instead of rejecting unconditionally", "bridge_swap.bend",
         "  Tss.rotate.curve(on_curve, s, tc, sender, lead_zeros, old_sig_ok, new_sig_ok, now, soft_delay, params_hash, dp_active)",
         "  Tss.rotate.curve(Bool.or(on_curve, Bool.not(dp_active)), s, tc, sender, lead_zeros, old_sig_ok, new_sig_ok, now, soft_delay, params_hash, dp_active)"),
        # D4: Wrap / Unwrap / Revoke / Redeem conservation (3)
        ("unwrap-allows-duplicate-tx-log", "UnwrapStore.register skips duplicate (tx_hash, log_idx) check allowing double-registration", "bridge_swap.bend",
         "  UnwrapStore.register.go(UnwrapStore.has(xs, tx, log), xs, tx, log, amount, reg_height)",
         "  UnwrapStore.register.go(False{}, xs, tx, log, amount, reg_height)"),
        ("redeem-skips-revoked-check", "Bridge.redeem ignores revoked flag allowing redemption of revoked unwrap requests", "bridge_swap.bend",
         "          match rev:\n            case True{}:\n              RedeemErrRevoked{}\n            case False{}:\n              Bridge.redeem.delay(",
         "          match rev:\n            case True{}:\n              Bridge.redeem.delay(\n                Nat.is_lt(Nat.sub(now, rh), cur_delay),\n                store, bridge_bal, tx, log, amt, owned\n              )\n            case False{}:\n              Bridge.redeem.delay("),
        ("redeem-delay-off-by-one-gt", "Bridge.redeem rejects exact now - reg_height == cur_delay using <= instead of <", "bridge_swap.bend",
         "                Nat.is_lt(Nat.sub(now, rh), cur_delay),\n                store, bridge_bal, tx, log, amt, owned",
         "                Nat.is_le(Nat.sub(now, rh), cur_delay),\n                store, bridge_bal, tx, log, amt, owned"),
        # D5: Swap decay, signature binding & claim-once (3)
        ("swap-decay-drops-plus-one", "Swap.decay_pct drops +1 in (epoch - 90 + 1) / 30 shifting decay start from epoch 119 to 120", "bridge_swap.bend",
         "        Nat.is_gt(Nat.mul(10n, Nat.div(Nat.add(Nat.sub(epoch, 90n), 1n), 30n)), 100n),\n        Nat.mul(10n, Nat.div(Nat.add(Nat.sub(epoch, 90n), 1n), 30n))",
         "        Nat.is_gt(Nat.mul(10n, Nat.div(Nat.sub(epoch, 90n), 30n)), 100n),\n        Nat.mul(10n, Nat.div(Nat.sub(epoch, 90n), 30n))"),
        ("swap-retrieve-forgets-zero-entry", "Swap.retrieve returns unzeroed entries allowing unbounded swap replay minting", "bridge_swap.bend",
         "      SwapOk{\n        SwapStore.zero(entries, key_id),",
         "      SwapOk{\n        entries,"),
        ("swap-sig-ignores-sender-address", "Swap.retrieve skips sig_bound_addr == sender check allowing cross-address signature theft", "bridge_swap.bend",
         "      Swap.retrieve.sig(Bool.and(sig_valid, Nat.is_eq(sig_bound_addr, sender)), entries, key_id, epoch)",
         "      Swap.retrieve.sig(sig_valid, entries, key_id, epoch)"),
    ],
    "sync_reorg": [
        # S1: Stage-2 parallel pre-verification sentinel precedence (3)
        ("preverify-checks-sig-before-empty", "MomentumStatic.parallel checks preverified sig bit before sig_empty returning ErrMSigInvalid", "sync_reorg.bend",
         "  match h_ok:\n    case False{}:\n      ErrMHashInvalid{}\n    case True{}:\n      match sig_empty:\n        case True{}:\n          ErrMSigMissing{}",
         "  match h_ok:\n    case False{}:\n      ErrMHashInvalid{}\n    case True{}:\n      match sig_empty:\n        case True{}:\n          MomentumStatic.parallel.sig(MomentumStatic.consult_bit(sig_checked, sig_bit, sig_valid))"),
        ("preverify-account-checks-hash-before-zero", "AccountVerify.parallel checks preverified hash bit before hash_zero returning ErrAbHashInvalid", "sync_reorg.bend",
         "  match pre hash_zero:\n    case AbPreverify{_, _, _, _, _, _, _, _, _, _} True{}:\n      ErrAbHashMissing{}",
         "  match pre hash_zero:\n    case AbPreverify{hc, hv, sc, sv, pc, pv, tc, tv, cc, cv} True{}:\n      AccountVerify.parallel.hash(\n        MomentumStatic.consult_bit(hc, hv, hash_ok),\n        sig_empty, pk_empty,\n        sc, sv, sig_valid,\n        diff_ge_2_63, pc, pv, pow_ok,\n        MomentumStatic.consult_bit(tc, tv, Bool.not(abi_trailing)),\n        MomentumStatic.consult_bit(cc, cv, Bool.not(abi_noncanon)),\n        dp_active\n      )"),
        ("preverify-drops-dp-trailing-bytes", "AccountVerify.abi_check returns ErrAbHashInvalid instead of ErrAbTrailingBytes post-DP", "sync_reorg.bend",
         "      match dp_active:\n        case True{}:\n          ErrAbTrailingBytes{}",
         "      match dp_active:\n        case True{}:\n          ErrAbHashInvalid{}"),
        # S2: Stage-4b off-thread ChangesHash ordering, unwind & split C3 disposition (5)
        ("stage4b-skips-lower-height-barrier", "Stage4b.resolve reports higher-height sync error before draining lower-height ChangesHash jobs", "sync_reorg.bend",
         "def Stage4b.resolve(+run: StagedRun) -> BatchOutcome:\n  match run:\n    case StagedRun{spec_i, jobs, sf, si, _, sd}:\n      Stage4b.drain_jobs(jobs, spec_i, sf, si, sd)",
         "def Stage4b.resolve(+run: StagedRun) -> BatchOutcome:\n  match run:\n    case StagedRun{spec_i, jobs, sf, si, _, sd}:\n      match sf:\n        case True{}:\n          BatchOutcome{si, si, True{}, si, sd}\n        case False{}:\n          Stage4b.drain_jobs(jobs, spec_i, sf, si, sd)"),
        ("stage4b-reports-producer-before-ch", "Stage4b.stage_post drops height j ChangesHash job on PostProducerInvalid masking ChangesHash error", "sync_reorg.bend",
         "    case PostProducerInvalid{}:\n      # Post-changesHash failure: job for idx MUST still be checked before reporting!\n      StagedRun{\n        1n+idx,\n        Con{ChJob{idx, clen, ab_ok, mom_ok}, Nil{}},\n        True{}, idx, True{}, DispPoisoning{}\n      }",
         "    case PostProducerInvalid{}:\n      StagedRun{\n        idx,\n        Nil{},\n        True{}, idx, True{}, DispPoisoning{}\n      }"),
        ("stage4b-forgets-index-unwind", "Stage4b.drain_jobs leaks speculative in-RAM indexes_len instead of unwinding to job_idx on mismatch", "sync_reorg.bend",
         "    case Con{ChJob{jidx, clen, ab_ok, mom_ok}, t}:\n      Stage4b.drain_jobs.step(\n        Stage4b.check_ch(clen, ab_ok, mom_ok),\n        jidx,\n        Stage4b.drain_jobs(t, spec_indexes, sync_failed, sync_idx, sync_disp)\n      )",
         "    case Con{ChJob{jidx, clen, ab_ok, mom_ok}, t}:\n      Stage4b.drain_jobs.step(\n        Stage4b.check_ch(clen, ab_ok, mom_ok),\n        spec_indexes,\n        Stage4b.drain_jobs(t, spec_indexes, sync_failed, sync_idx, sync_disp)\n      )"),
        ("stage4b-nonempty-mom-ch-poisons-alt-sig", "Stage4b.classify_mom_ch poisons rejected_candidates on Content.len() > 0 Momentum.ChangesHash mismatch", "sync_reorg.bend",
         "def Stage4b.classify_mom_ch(+content_len: Nat) -> Disposition:\n  match content_len:\n    case 0n:\n      DispPoisoning{}\n    case 1n+_:\n      DispUncommittedBody{}",
         "def Stage4b.classify_mom_ch(+content_len: Nat) -> Disposition:\n  match content_len:\n    case 0n:\n      DispPoisoning{}\n    case 1n+_:\n      DispPoisoning{}"),
        ("stage4b-empty-mom-ch-skips-poison", "Stage4b.classify_mom_ch treats empty-content Momentum.ChangesHash mismatch as non-poisoning", "sync_reorg.bend",
         "def Stage4b.classify_mom_ch(+content_len: Nat) -> Disposition:\n  match content_len:\n    case 0n:\n      DispPoisoning{}\n    case 1n+_:\n      DispUncommittedBody{}",
         "def Stage4b.classify_mom_ch(+content_len: Nat) -> Disposition:\n  match content_len:\n    case 0n:\n      DispUncommittedBody{}\n    case 1n+_:\n      DispUncommittedBody{}"),
        # S3: Who is penalised and what is remembered (7)
        ("uncommitted-body-poisons-rejected", "Failure.poisons poisons rejected_candidates on FailUncommittedBody enabling honest-peer DoS", "sync_reorg.bend",
         "    case FailMissingParent{hash_ok}:\n      hash_ok\n    case _:\n      False{}",
         "    case FailMissingParent{hash_ok}:\n      hash_ok\n    case FailUncommittedBody{}:\n      True{}\n    case _:\n      False{}"),
        ("clock-dependent-poisons-rejected", "Failure.poisons remembers a momentum that is only ahead of the clock, so it is refused for good", "sync_reorg.bend",
         "    case FailMissingParent{hash_ok}:\n      hash_ok\n    case _:\n      False{}",
         "    case FailMissingParent{hash_ok}:\n      hash_ok\n    case FailClockDependent{}:\n      True{}\n    case _:\n      False{}"),
        ("missing-parent-poisons-forged-hash", "Failure.poisons skips reorg.go:363 m.ComputeHash() == m.Hash, so forged bytes block the momentum they name", "sync_reorg.bend",
         "    case FailMissingParent{hash_ok}:\n      hash_ok\n",
         "    case FailMissingParent{_}:\n      True{}\n"),
        ("vm-run-panic-spares-peer", "Failure.quarantines spares the peer whose block panics the VM violating momentum_vm.go UncommittedBodyError", "sync_reorg.bend",
         "def Failure.quarantines(+f: FailureKind) -> Bool:\n  match f:\n",
         "def Failure.quarantines(+f: FailureKind) -> Bool:\n  match f:\n    case FailVmRunPanic{}:\n      False{}\n"),
        ("internal-failure-quarantines-peer", "Failure.quarantines blames the peer for a failure of this node violating reorg.go:307-316", "sync_reorg.bend",
         "    case FailInternalOrStore{}:\n      False{}\n",
         "    case FailInternalOrStore{}:\n      True{}\n"),
        ("deferred-import-quarantines-peer", "Failure.quarantines blames the peer for an import put off by this node violating reorg.go:304", "sync_reorg.bend",
         "    case FailImportDeferred{_}:\n      False{}\n",
         "    case FailImportDeferred{_}:\n      True{}\n"),
        ("misplaced-batch-quarantines-peer", "Failure.quarantines blames the peer for a batch that does not attach within the reorg cap", "sync_reorg.bend",
         "    case FailBatchMisplaced{}:\n      False{}\n",
         "    case FailBatchMisplaced{}:\n      True{}\n"),
        # S4: Strict > 30 reorg cap, side-chain length & restore threshold (3)
        ("reorg-cap-uses-ge-30", "Reorg.check rejects exact depth == 30 using >= 30 instead of Go chain_bridge.go:483 > 30", "sync_reorg.bend",
         "        Nat.is_gt(Nat.sub(frontier_h, target_h), 30n),",
         "        Nat.is_ge(Nat.sub(frontier_h, target_h), 30n),"),
        ("reorg-accepts-equal-length-sidechain", "Reorg.check accepts tail_h == frontier_h using >= instead of strict > per chain_bridge.go:494", "sync_reorg.bend",
         "        Nat.is_gt(tail_h, frontier_h),",
         "        Nat.is_ge(tail_h, frontier_h),"),
        ("reorg-keeps-shorter-failed-prefix", "Reorg.after_failure keeps failed replacement prefix at committed == removed_len using >= instead of >", "sync_reorg.bend",
         "  Reorg.after_failure.go(Nat.is_gt(committed, removed_len), target_h, removed_len, committed)",
         "  Reorg.after_failure.go(Nat.is_ge(committed, removed_len), target_h, removed_len, committed)"),
        # S5: Peer request budget 8x DB-miss penalty (1)
        ("budget-miss-uses-1x-cost", "Budget.lookup_cost charges 1 instead of 8 on DB miss defeating random-hash DoS protection", "sync_reorg.bend",
         "def Budget.lookup_cost(+is_miss: Bool) -> Nat:\n  match is_miss:\n    case True{}:\n      8n\n    case False{}:\n      1n",
         "def Budget.lookup_cost(+is_miss: Bool) -> Nat:\n  match is_miss:\n    case True{}:\n      1n\n    case False{}:\n      1n"),
    ],
    "selector_rpc": [
        # S1: ContentSelector cross-address ordering (1)
        ("selector-tiebreak-smaller-hash", "Sel.compare breaks an exact price tie by the smaller hash, the AccountPool polarity, instead of bytes.Compare larger-hash-first", "selector_rpc.bend",
         "    case EQ{}:\n      Nat.cmp(ha, hb)",
         "    case EQ{}:\n      Nat.cmp(hb, ha)"),
        # S2: skippedAddresses contiguity & atomic contract batches (3)
        ("selector-user-skip-forgets-poison", "Sel.user skips a user block without adding its address to skippedAddresses, so a later descendant commits over a gap", "selector_rpc.bend",
         "    case False{}:\n      St{out, batch, Con{Blk.addr(b), skipped}}",
         "    case False{}:\n      St{out, batch, skipped}"),
        ("selector-commits-dangling-contract-send", "Sel.contract flushes the batch on a ContractSend, committing embedded sends without their ContractReceive", "selector_rpc.bend",
         "    case True{}:\n      St{out, Blks.app(batch, Con{b, Nil{}}), skipped}",
         "    case True{}:\n      Sel.flush(Contract.admit(cfg, out, Blks.app(batch, Con{b, Nil{}})), out, batch, b, skipped)"),
        ("selector-contract-partial-commit", "Sel.flush commits the pending ContractSend prefix of a dropped contract batch instead of dropping the whole batch", "selector_rpc.bend",
         "    case False{}:\n      St{out, Nil{}, Addrs.mark(Blks.app(batch, Con{b, Nil{}}), skipped)}",
         "    case False{}:\n      St{Blks.app(out, batch), Nil{}, Addrs.mark(Blks.app(batch, Con{b, Nil{}}), skipped)}"),
        # S3: the consensus budgets (4)
        ("selector-drops-wire-cap", "User.admit omits the exact RLP sizeEstimate + wireSize + entrySize > MaxDetailedMomentumWireSize check", "selector_rpc.bend",
         "        Nat.is_gt(Nat.add(Wire.fold(out, start), Nat.add(w, e)), mw),",
         "        False{},"),
        ("selector-drops-proto-cap", "User.admit omits the protoSizeEstimate + protoSize > MaxMomentumContentBytes check", "selector_rpc.bend",
         "        Nat.is_gt(Nat.add(Proto.fold(out, 0n), p), mp)\n      )",
         "        False{}\n      )"),
        ("selector-drops-contract-count-cap", "Contract.admit omits the len(contractBatch) + contractBlockCount > MaxContractBlocksInMomentum check", "selector_rpc.bend",
         "        Nat.is_gt(Nat.add(Blks.len(nb), CCount.fold(out, 0n)), mc),",
         "        False{},"),
        ("selector-drops-base-plasma-cap", "User.admit omits the basePlasma + block.BasePlasma > MaxBasePlasmaInMomentum check", "selector_rpc.bend",
         "        Nat.is_gt(Nat.add(Plasma.fold(out, 0n), bp), mpl),",
         "        False{},"),
        # S4: JSON-RPC batch caps (2)
        ("rpc-response-cap-uses-ge", "Rpc.exec trips the 25 MB response budget at bytes >= max instead of handler.go:200 strict bytes > max", "selector_rpc.bend",
         "      Rpc.exec.step(Nat.is_gt(nb, max), it, t, Rpc.exec(t, nb, max))",
         "      Rpc.exec.step(Nat.is_ge(nb, max), it, t, Rpc.exec(t, nb, max))"),
        ("rpc-omits-batch-item-cap", "Rpc.serve executes a batch of more than maxBatchRequests (1000) elements instead of rejecting it whole with -32600", "selector_rpc.bend",
         "    case False{}:\n      RpcRejectTooLarge{}",
         "    case False{}:\n      Rpc.batch(xs, max)"),
    ],
}


def check_catalog():
    """A mutant is found by its name, and its line in the log is its name
    and description: so names are unique within a rule, and both are plain."""
    for rule, mutants in MUTANTS.items():
        seen = set()
        for name, what, *_ in mutants:
            if not re.fullmatch(r"[a-z0-9]+(-[a-z0-9]+)*", name) or len(name) > 60:
                sys.exit("mutant %s/%r: a name is lower-case words joined by '-', at most 60 characters" % (rule, name))
            if name in seen:
                sys.exit("mutant %s/%s: the name is used twice in this rule" % (rule, name))
            seen.add(name)
            if not re.fullmatch(r"[ -~]+", what):
                sys.exit("mutant %s/%s: its description must be one line of plain ASCII" % (rule, name))


def plain(b):
    """Bytes from a tool's output, made safe to print on one line."""
    return "".join(chr(c) if 32 <= c < 127 else "?" for c in b)[:300]


def read(path):
    try:
        with open(path, "rb") as f:
            return f.read()
    except OSError:
        return None


def answers(data, name):
    """The records of a witness run that answer for a mutant: the lines that
    begin with its name and a space. Compared as bytes, whole."""
    if data is None:
        return []
    key = name.encode() + b" "
    return [r for r in data.split(b"\n") if r.startswith(key)]


def judge(rule, name, d):
    """One line for mutants.log. run.sh leaves in d:
         mode       witnessed | unnamed | proofs-only
         model.txt  the witnesses on the unchanged model (witnessed only),
                    and model.ok if that run ended well
         applied    present if the mutant went into the copy
         proofs.txt the proof check of the copy
         witness.txt, witness.ok   the witnesses on the copy
    Returns (caught, line)."""
    what = dict((n, w) for n, w, *_ in MUTANTS[rule])[name]
    head = "%s/%s: %s" % (rule, name, what)
    mode = (read(os.path.join(d, "mode")) or b"").strip().decode("ascii", "replace")
    if mode not in ("witnessed", "unnamed", "proofs-only"):
        return False, "MISSED   %s; run.sh did not say how to judge this rule" % head
    if not os.path.exists(os.path.join(d, "applied")):
        return False, "MISSED   %s; the mutant could not be put into the model (see mutants-detail.log)" % head
    proofs = read(os.path.join(d, "proofs.txt")) or b""
    records = proofs.split(b"\n")
    if not any(r.startswith(b"SOME PROOFS FAIL") for r in records):
        return False, "MISSED   %s" % head
    where = plain(next((r[len(b"Location: "):] for r in records if r.startswith(b"Location: ")), b"?"))
    if mode == "unnamed":
        return False, "MISSED   %s; the rule has a witness.bend but is not named in WITNESSED in run.sh" % head
    if mode == "proofs-only":
        return True, "caught   %s; first proof to break: %s (this rule is not named in WITNESSED)" % (head, where)
    if not os.path.exists(os.path.join(d, "model.ok")):
        return False, "MISSED   %s; witness.bend is missing or did not run on the model" % head
    on_model = answers(read(os.path.join(d, "model.txt")), name)
    if on_model != [name.encode() + b" True"]:
        return False, "MISSED   %s; on the model its witness must answer once, exactly True; %d answers found (see mutants-detail.log)" % (head, len(on_model))
    if not os.path.exists(os.path.join(d, "witness.ok")):
        return False, "MISSED   %s; with the mutant its witness did not run" % head
    got = answers(read(os.path.join(d, "witness.txt")), name)
    if got == [name.encode() + b" False"]:
        return True, "caught   %s; a law is false at its witness; first proof to break: %s" % (head, where)
    if got == [name.encode() + b" True"]:
        return False, "MISSED   %s; the proofs break at %s, but its witness still holds, so no law is shown false" % (head, where)
    return False, "MISSED   %s; with the mutant its witness must answer once, exactly True or False; %d answers found (see mutants-detail.log)" % (head, len(got))


def main():
    check_catalog()
    if len(sys.argv) == 5 and sys.argv[1] == "--judge":
        rule, name, d = sys.argv[2], sys.argv[3], sys.argv[4]
        if name not in [n for n, *_ in MUTANTS.get(rule, [])]:
            print("MISSED   %s/%s: no such mutant" % (plain(rule.encode()), plain(name.encode())))
            return 1
        caught, line = judge(rule, name, d)
        print(plain(line.encode()))
        return 0 if caught else 1
    if len(sys.argv) == 3 and sys.argv[1] == "--list":
        rule = os.path.basename(os.path.normpath(sys.argv[2]))
        for name, what, *_ in MUTANTS.get(rule, []):
            print("%s\t%s" % (name, what))
        return 0
    if len(sys.argv) == 5 and sys.argv[1] == "--apply":
        rule, want, copy = sys.argv[2], sys.argv[3], sys.argv[4]
        for name, _, fname, old, new in MUTANTS.get(rule, []):
            if name != want:
                continue
            path = os.path.join(copy, rule, fname)
            with open(path) as f:
                text = f.read()
            if text.count(old) != 1:
                sys.exit("mutant %s/%s: its text occurs %d times in %s, want 1" % (rule, name, text.count(old), fname))
            with open(path, "w") as f:
                f.write(text.replace(old, new))
            return 0
        sys.exit("no mutant named %s in rule %s" % (want, rule))
    sys.exit(__doc__)


if __name__ == "__main__":
    sys.exit(main())
