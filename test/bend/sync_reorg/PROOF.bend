import Base
import ../ledger/nat.bend as N
import ../plasma/arith.bend as A
import ./sync_reorg.bend as M
import ./LAWS.bend as L

# Machine-checked proofs of all 24 laws in test/bend/sync_reorg/LAWS.bend.
# ZERO @unsafe, ZERO ?TODO.

# =============================================================================
# Basic Equality & Arithmetic Lemmas
# =============================================================================

def bool_and_intro(+a: Bool, +b: Bool, pa: {a == True{} : Bool}, pb: {b == True{} : Bool}) -> {Bool.and(a, b) == True{} : Bool}:
  %Equal.sym(Bool, a, True{}, pa) : {Bool.and(_, b) == True{} : Bool}
  %Equal.sym(Bool, b, True{}, pb) : {Bool.and(True{}, _) == True{} : Bool}
  {==}

def bool_eq_refl(+b: Bool) -> {L.bool_eq(b, b) == True{} : Bool}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def nat_eq_refl(+n: Nat) -> {Nat.is_eq(n, n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+k:
      nat_eq_refl(k)

def nat_le_refl(+n: Nat) -> {Nat.is_le(n, n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+k:
      nat_le_refl(k)

def nat_lt_self_false(+n: Nat) -> {Nat.is_lt(n, n) == False{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+k:
      nat_lt_self_false(k)

def nat_gt_self_false(+n: Nat) -> {Nat.is_gt(n, n) == False{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+k:
      nat_gt_self_false(k)

def nat_gt_add_succ(+x: Nat, +y: Nat) -> {Nat.is_gt(1n+Nat.add(x, y), x) == True{} : Bool}:
  match x:
    case 0n:
      {==}
    case 1n+k:
      nat_gt_add_succ(k, y)

def nat_lt_add_succ(+x: Nat, +y: Nat) -> {Nat.is_lt(x, 1n+Nat.add(x, y)) == True{} : Bool}:
  match x:
    case 0n:
      {==}
    case 1n+k:
      nat_lt_add_succ(k, y)

def nat_lt_add_zero_right(+x: Nat, +y: Nat) -> {Nat.is_gt(x, Nat.add(x, y)) == False{} : Bool}:
  match x:
    case 0n:
      match y:
        case 0n:
          {==}
        case 1n+_:
          {==}
    case 1n+k:
      nat_lt_add_zero_right(k, y)

def nat_sub_add_cancel(+a: Nat, +b: Nat) -> {Nat.sub(Nat.add(a, b), a) == b : Nat}:
  match a:
    case 0n:
      match b:
        case 0n:
          {==}
        case 1n+k:
          {==}
    case 1n+k:
      nat_sub_add_cancel(k, b)

def nat_add_succ_r(+a: Nat, +b: Nat) -> {Nat.add(a, 1n+b) == 1n+Nat.add(a, b) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+k:
      %Equal.sym(Nat, Nat.add(k, 1n+b), 1n+Nat.add(k, b), nat_add_succ_r(k, b)) : {1n+_ == 1n+1n+Nat.add(k, b) : Nat}
      {==}

def nat_gt_add_left(+t: Nat, +c: Nat, +r: Nat) -> {Nat.is_gt(Nat.add(t, c), Nat.add(t, r)) == Nat.is_gt(c, r) : Bool}:
  match t:
    case 0n:
      {==}
    case 1n+k:
      nat_gt_add_left(k, c, r)

def nat_le_gt_false(+d: Nat, +m: Nat, h: {Nat.is_le(d, m) == True{} : Bool}) -> {Nat.is_gt(d, m) == False{} : Bool}:
  match d m:
    case 0n 0n:
      {==}
    case 0n 1n+_:
      {==}
    case 1n+dk 0n:
      Equal.sym(Bool, False{}, True{}, h)
    case 1n+dk 1n+mk:
      nat_le_gt_false(dk, mk, h)

def nat_min_le_right_go(+a: Nat, +b: Nat, +c: Bool, +hc: {Nat.is_le(a, b) == c : Bool}) -> {Nat.is_le(M.Budget.min(a, b), b) == True{} : Bool}:
  match c:
    case True{}:
      %Equal.sym(Bool, Nat.is_le(a, b), True{}, hc) : {Nat.is_le(M.Budget.min.go(_, a, b), b) == True{} : Bool}
      hc
    case False{}:
      %Equal.sym(Bool, Nat.is_le(a, b), False{}, hc) : {Nat.is_le(M.Budget.min.go(_, a, b), b) == True{} : Bool}
      nat_le_refl(b)

def mom_res_eq_refl(+r: M.MomStaticRes) -> {L.mom_res_eq(r, r) == True{} : Bool}:
  match r:
    case M.MomStaticOk{}:
      {==}
    case M.ErrMHashInvalid{}:
      {==}
    case M.ErrMSigMissing{}:
      {==}
    case M.ErrMPkMissing{}:
      {==}
    case M.ErrMSigInvalid{}:
      {==}

def ab_res_eq_refl(+r: M.AbVerifyRes) -> {L.ab_res_eq(r, r) == True{} : Bool}:
  match r:
    case M.AbOk{}:
      {==}
    case M.ErrAbHashMissing{}:
      {==}
    case M.ErrAbHashInvalid{}:
      {==}
    case M.ErrAbSigMissing{}:
      {==}
    case M.ErrAbPkMissing{}:
      {==}
    case M.ErrAbSigInvalid{}:
      {==}
    case M.ErrAbPowInvalid{}:
      {==}
    case M.ErrAbTrailingBytes{}:
      {==}

def disp_eq_refl(+d: M.Disposition) -> {L.disp_eq(d, d) == True{} : Bool}:
  match d:
    case M.DispOk{}:
      {==}
    case M.DispPoisoning{}:
      {==}
    case M.DispQuarantineOnly{}:
      {==}
    case M.DispUncommittedBody{}:
      {==}
    case M.DispNoPenalty{}:
      {==}
    case M.DispDeferred{u}:
      nat_eq_refl(u)

def outcome_eq_refl(+o: M.BatchOutcome) -> {L.outcome_eq(o, o) == True{} : Bool}:
  match o:
    case M.BatchOutcome{c, i, f, fi, d}:
      bool_and_intro(
        Nat.is_eq(c, c),
        Bool.and(Nat.is_eq(i, i), Bool.and(L.bool_eq(f, f), Bool.and(Nat.is_eq(fi, fi), L.disp_eq(d, d)))),
        nat_eq_refl(c),
        bool_and_intro(
          Nat.is_eq(i, i),
          Bool.and(L.bool_eq(f, f), Bool.and(Nat.is_eq(fi, fi), L.disp_eq(d, d))),
          nat_eq_refl(i),
          bool_and_intro(
            L.bool_eq(f, f),
            Bool.and(Nat.is_eq(fi, fi), L.disp_eq(d, d)),
            bool_eq_refl(f),
            bool_and_intro(
              Nat.is_eq(fi, fi),
              L.disp_eq(d, d),
              nat_eq_refl(fi),
              disp_eq_refl(d)
            )
          )
        )
      )

# =============================================================================
# S1 Proofs (Laws 1-4)
# =============================================================================

def L.parallel_preverify_matches_serial_momentum(hash_ok, sig_empty, pk_empty, sig_valid):
  match hash_ok sig_empty pk_empty sig_valid:
    case False{} _ _ _:
      {==}
    case True{} True{} _ _:
      {==}
    case True{} False{} True{} _:
      {==}
    case True{} False{} False{} False{}:
      {==}
    case True{} False{} False{} True{}:
      {==}

def ab_abi_eq(+abi_trailing: Bool, +abi_noncanon: Bool, +dp_active: Bool) -> {L.ab_res_eq(M.AccountVerify.parallel.abi(Bool.not(abi_trailing), Bool.not(abi_noncanon), dp_active), M.AccountVerify.abi_check(abi_trailing, abi_noncanon, dp_active)) == True{} : Bool}:
  match abi_trailing abi_noncanon dp_active:
    case True{} _ True{}:
      {==}
    case True{} _ False{}:
      {==}
    case False{} True{} _:
      {==}
    case False{} False{} _:
      {==}

def L.parallel_preverify_matches_serial_account(hash_zero, hash_ok, sig_empty, pk_empty, sig_valid, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon, dp_active):
  match hash_zero hash_ok sig_empty pk_empty sig_valid diff_ge_2_63 pow_ok:
    case True{} _ _ _ _ _ _:
      {==}
    case False{} False{} _ _ _ _ _:
      {==}
    case False{} True{} True{} _ _ _ _:
      {==}
    case False{} True{} False{} True{} _ _ _:
      {==}
    case False{} True{} False{} False{} False{} _ _:
      {==}
    case False{} True{} False{} False{} True{} True{} _:
      {==}
    case False{} True{} False{} False{} True{} False{} False{}:
      {==}
    case False{} True{} False{} False{} True{} False{} True{}:
      ab_abi_eq(abi_trailing, abi_noncanon, dp_active)

def L.preverify_empty_sig_and_zero_hash_precedence(pk_empty, sig_valid, hash_ok, sig_empty, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon, dp_active):
  {==}

def L.preverify_dp_trailing_bytes_precedence(abi_noncanon):
  {==}

# =============================================================================
# S2 Proofs (Laws 5-9)
# =============================================================================

def stage4b_resolve_cons_post_none_gen(
  +idx: Nat,
  +h_num: Nat,
  +mh: Nat,
  +t: +List<M.BatchItem>,
  +rest_run: M.StagedRun,
  +ab_ok: Bool,
  +mom_ok: Bool,
  +clen: Nat,
  ih: {L.outcome_eq(M.Stage4b.resolve(rest_run), M.Stage4.serial_go(t, 1n+idx)) == True{} : Bool}
) -> {L.outcome_eq(M.Stage4b.resolve(M.Stage4b.prepend_job(M.ChJob{idx, clen, ab_ok, mom_ok}, rest_run)), M.Stage4.serial_go(Con{M.BatchItem{h_num, mh, clen, M.PreNone{}, ab_ok, mom_ok, M.PostNone{}}, t}, idx)) == True{} : Bool}:
  match rest_run:
    case M.StagedRun{spec_i, jobs_t, sf, si, sp, sd}:
      match ab_ok mom_ok clen:
        case False{} _ _:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
        case True{} False{} 0n:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})
        case True{} False{} 1n+_:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
        case True{} True{} _:
          ih

def stage4b_post_prod_case(+idx: Nat, +ab_ok: Bool, +mom_ok: Bool, +clen: Nat) -> {L.outcome_eq(M.Stage4b.drain_jobs.step(M.Stage4b.check_ch(clen, ab_ok, mom_ok), idx, M.BatchOutcome{idx, idx, True{}, idx, M.DispQuarantineOnly{}}), M.Stage4.serial_go.step(M.Stage4b.check_ch(clen, ab_ok, mom_ok), idx, M.BatchOutcome{idx, idx, True{}, idx, M.DispQuarantineOnly{}})) == True{} : Bool}:
  match ab_ok mom_ok clen:
    case False{} _ _:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
    case True{} False{} 0n:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})
    case True{} False{} 1n+_:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
    case True{} True{} _:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispQuarantineOnly{}})

def stage4b_post_prod_full(+idx: Nat, +clen: Nat, +rest_out: M.BatchOutcome) -> {L.outcome_eq(M.Stage4b.drain_jobs.step(M.Stage4b.classify_mom_ch(clen), idx, M.BatchOutcome{idx, idx, True{}, idx, M.DispQuarantineOnly{}}), M.Stage4.serial_go.step(M.Stage4b.classify_mom_ch(clen), idx, rest_out)) == True{} : Bool}:
  match clen:
    case 0n:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})
    case 1n+_:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})

def stage4b_eq_serial_go(+xs: +List<M.BatchItem>, +idx: Nat) -> {L.outcome_eq(M.Stage4b.resolve(M.Stage4b.stage_sync_go(xs, idx)), M.Stage4.serial_go(xs, idx)) == True{} : Bool}:
  match xs:
    case Nil{}:
      outcome_eq_refl(M.BatchOutcome{idx, idx, False{}, 0n, M.DispOk{}})
    case Con{M.BatchItem{h_num, mh, clen, pre_err, ab_ok, mom_ok, post_err}, t}:
      match pre_err:
        case M.PreHeaderInvalid{}:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})
        case M.PreStaticInvalid{}:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispQuarantineOnly{}})
        case M.PreVmRunPanic{}:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
        case M.PreInternal{}:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispNoPenalty{}})
        case M.PreImportDeferred{u}:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispDeferred{u}})
        case M.PreNone{}:
          match ab_ok mom_ok post_err:
            case False{} _ M.PostProducerInvalid{}:
              outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
            case True{} False{} M.PostProducerInvalid{}:
              stage4b_post_prod_full(idx, clen, M.Stage4.serial_go(t, 1n+idx))
            case True{} True{} M.PostProducerInvalid{}:
              outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispQuarantineOnly{}})
            case ab mom M.PostNone{}:
              stage4b_resolve_cons_post_none_gen(
                idx, h_num, mh, t,
                M.Stage4b.stage_sync_go(t, 1n+idx),
                ab, mom, clen,
                stage4b_eq_serial_go(t, 1n+idx)
              )

def L.stage4b_changes_hash_matches_serial(batch):
  stage4b_eq_serial_go(batch, 0n)

def check_lower_item0_ab_fail_rest(
  +clen1: Nat,
  +rest_run: M.StagedRun
) -> {L.check_lower_ch_wins(M.Stage4b.resolve(M.Stage4b.prepend_job(M.ChJob{0n, clen1, False{}, True{}}, rest_run)), 0n, M.DispUncommittedBody{}) == True{} : Bool}:
  match rest_run:
    case M.StagedRun{spec_i, jobs_t, sf, si, sp, sd}:
      {==}

def L.stage4b_lower_height_ch_mismatch_beats_higher_error_and_unwinds(h1, mh1, clen1, post1, h2, mh2, clen2, pre2, ab2, mom2, post2, tail):
  match post1:
    case M.PostProducerInvalid{}:
      {==}
    case M.PostNone{}:
      check_lower_item0_ab_fail_rest(clen1, M.Stage4b.stage_sync_go(Con{M.BatchItem{h2, mh2, clen2, pre2, ab2, mom2, post2}, tail}, 1n))

def L.stage4b_within_height_ch_precedes_post_ch_error(h, mh, clen, rest):
  {==}

def check_lower_item0_mom_fail_rest(
  +rest_run: M.StagedRun,
  +clen: Nat
) -> {L.check_lower_ch_wins(M.Stage4b.resolve(M.Stage4b.prepend_job(M.ChJob{0n, clen, True{}, False{}}, rest_run)), 0n, M.Stage4b.classify_mom_ch(clen)) == True{} : Bool}:
  match rest_run clen:
    case M.StagedRun{spec_i, jobs_t, sf, si, sp, sd} 0n:
      {==}
    case M.StagedRun{spec_i, jobs_t, sf, si, sp, sd} 1n+_:
      {==}

def L.stage4b_nonempty_content_mom_ch_never_poisons_alt_sig(h, mh, extra, post, rest):
  match post:
    case M.PostProducerInvalid{}:
      {==}
    case M.PostNone{}:
      check_lower_item0_mom_fail_rest(M.Stage4b.stage_sync_go(rest, 1n), 1n+extra)

def L.stage4b_empty_content_mom_ch_poisons_rejected_candidates(h, mh, post, rest):
  match post:
    case M.PostProducerInvalid{}:
      {==}
    case M.PostNone{}:
      check_lower_item0_mom_fail_rest(M.Stage4b.stage_sync_go(rest, 1n), 0n)

# =============================================================================
# S3 Proofs (Laws 10-13)
# =============================================================================

def ttl_add_has_now(+xs: +List<M.TtlEntry>, +key: Nat, +now: Nat, +ttl: Nat) -> {M.TtlSet.has(M.TtlSet.add(xs, key, now, 1n+ttl), key, now) == True{} : Bool}:
  %Equal.sym(Bool, Nat.is_eq(key, key), True{}, nat_eq_refl(key)) : {Bool.or(Bool.and(_, Nat.is_lt(now, Nat.add(now, 1n+ttl))), M.TtlSet.has(xs, key, now)) == True{} : Bool}
  %Equal.sym(Nat, Nat.add(now, 1n+ttl), 1n+Nat.add(now, ttl), nat_add_succ_r(now, ttl)) : {Bool.or(Nat.is_lt(now, _), M.TtlSet.has(xs, key, now)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_lt(now, 1n+Nat.add(now, ttl)), True{}, nat_lt_add_succ(now, ttl)) : {Bool.or(_, M.TtlSet.has(xs, key, now)) == True{} : Bool}
  {==}

def L.uncommitted_body_quarantines_peer_never_poisons_hash(rej, quar, mom_hash, peer, now, ttl, not_rej):
  %Equal.sym(Bool, M.TtlSet.has(rej, mom_hash, now), False{}, not_rej) : {Bool.and(Bool.not(_), M.TtlSet.has(M.TtlSet.add(quar, peer, now, 1n+ttl), peer, now)) == True{} : Bool}
  ttl_add_has_now(quar, peer, now, ttl)

def failure_outcomes_intro(
  +peer_only: Bool,
  +both: Bool,
  +neither: Bool,
  p_peer: {peer_only == True{} : Bool},
  p_both: {both == True{} : Bool},
  p_neither: {neither == True{} : Bool}
) -> {Bool.and(Bool.and(peer_only, Bool.and(peer_only, Bool.and(peer_only, Bool.and(peer_only, Bool.and(peer_only, both))))), Bool.and(neither, Bool.and(neither, Bool.and(neither, neither)))) == True{} : Bool}:
  %Equal.sym(Bool, peer_only, True{}, p_peer) : {Bool.and(Bool.and(_, Bool.and(_, Bool.and(_, Bool.and(_, Bool.and(_, both))))), Bool.and(neither, Bool.and(neither, Bool.and(neither, neither)))) == True{} : Bool}
  %Equal.sym(Bool, both, True{}, p_both) : {Bool.and(_, Bool.and(neither, Bool.and(neither, Bool.and(neither, neither)))) == True{} : Bool}
  %Equal.sym(Bool, neither, True{}, p_neither) : {Bool.and(_, Bool.and(_, Bool.and(_, _))) == True{} : Bool}
  {==}

def L.only_failures_of_the_sender_quarantine_and_only_committed_ones_poison(rej, quar, mom_hash, peer, now, ttl, until):
  failure_outcomes_intro(
    L.quarantines_peer_spares_hash(M.FailVmRunPanic{}, rej, quar, mom_hash, peer, now, ttl),
    L.quarantines_peer_and_poisons_hash(M.FailMissingParent{True{}}, rej, quar, mom_hash, peer, now, ttl),
    L.spares_peer_and_hash(M.FailInternalOrStore{}, rej, quar, mom_hash, peer, now, ttl),
    bool_and_intro(
      L.bool_eq(M.TtlSet.has(rej, mom_hash, now), M.TtlSet.has(rej, mom_hash, now)),
      M.TtlSet.has(M.TtlSet.add(quar, peer, now, 1n+ttl), peer, now),
      bool_eq_refl(M.TtlSet.has(rej, mom_hash, now)),
      ttl_add_has_now(quar, peer, now, ttl)
    ),
    bool_and_intro(
      M.TtlSet.has(M.TtlSet.add(rej, mom_hash, now, 1n+ttl), mom_hash, now),
      M.TtlSet.has(M.TtlSet.add(quar, peer, now, 1n+ttl), peer, now),
      ttl_add_has_now(rej, mom_hash, now, ttl),
      ttl_add_has_now(quar, peer, now, ttl)
    ),
    bool_and_intro(
      L.bool_eq(M.TtlSet.has(rej, mom_hash, now), M.TtlSet.has(rej, mom_hash, now)),
      L.bool_eq(M.TtlSet.has(quar, peer, now), M.TtlSet.has(quar, peer, now)),
      bool_eq_refl(M.TtlSet.has(rej, mom_hash, now)),
      bool_eq_refl(M.TtlSet.has(quar, peer, now))
    )
  )

def L.committed_consensus_failure_poisons_and_quarantines(rej, quar, mom_hash, peer, now, ttl):
  bool_and_intro(
    M.TtlSet.has(M.TtlSet.add(rej, mom_hash, now, 1n+ttl), mom_hash, now),
    M.TtlSet.has(M.TtlSet.add(quar, peer, now, 1n+ttl), peer, now),
    ttl_add_has_now(rej, mom_hash, now, ttl),
    ttl_add_has_now(quar, peer, now, ttl)
  )

def bool_or_false_r(+b: Bool) -> {Bool.or(b, False{}) == b : Bool}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def L.rejected_candidate_and_quarantine_ttl_expiry(key, until, t):
  %Equal.sym(Bool, Nat.is_eq(key, key), True{}, nat_eq_refl(key)) : {L.bool_eq(Bool.or(Bool.and(_, Nat.is_lt(t, until)), False{}), Nat.is_lt(t, until)) == True{} : Bool}
  %Equal.sym(Bool, Bool.or(Nat.is_lt(t, until), False{}), Nat.is_lt(t, until), bool_or_false_r(Nat.is_lt(t, until))) : {L.bool_eq(_, Nat.is_lt(t, until)) == True{} : Bool}
  bool_eq_refl(Nat.is_lt(t, until))

# =============================================================================
# S4 Proofs (Laws 14-17)
# =============================================================================

def reorg_check_30(+target_h: Nat, +extra_tail: Nat) -> {L.is_reorg_allowed(30n, M.Reorg.check(True{}, True{}, Nat.add(target_h, 30n), target_h, 1n+Nat.add(Nat.add(target_h, 30n), extra_tail))) == True{} : Bool}:
  %Equal.sym(Nat, Nat.sub(Nat.add(target_h, 30n), target_h), 30n, nat_sub_add_cancel(target_h, 30n)) : {L.is_reorg_allowed(30n, M.Reorg.check_len(Nat.is_gt(_, 30n), Nat.is_gt(1n+Nat.add(Nat.add(target_h, 30n), extra_tail), Nat.add(target_h, 30n)), _)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(1n+Nat.add(Nat.add(target_h, 30n), extra_tail), Nat.add(target_h, 30n)), True{}, nat_gt_add_succ(Nat.add(target_h, 30n), extra_tail)) : {L.is_reorg_allowed(30n, M.Reorg.check_len(False{}, _, 30n)) == True{} : Bool}
  {==}

def reorg_check_31(+target_h: Nat, +over: Nat, +extra_tail: Nat) -> {L.is_reorg_misplaced(M.Reorg.check(True{}, True{}, Nat.add(target_h, Nat.add(31n, over)), target_h, 1n+Nat.add(Nat.add(target_h, Nat.add(31n, over)), extra_tail))) == True{} : Bool}:
  %Equal.sym(Nat, Nat.sub(Nat.add(target_h, Nat.add(31n, over)), target_h), Nat.add(31n, over), nat_sub_add_cancel(target_h, Nat.add(31n, over))) : {L.is_reorg_misplaced(M.Reorg.check_len(Nat.is_gt(_, 30n), Nat.is_gt(1n+Nat.add(Nat.add(target_h, Nat.add(31n, over)), extra_tail), Nat.add(target_h, Nat.add(31n, over))), _)) == True{} : Bool}
  {==}

def L.reorg_depth_strict_gt_30_cap(target_h, extra_tail, over):
  bool_and_intro(
    L.is_reorg_allowed(30n, M.Reorg.check(True{}, True{}, Nat.add(target_h, 30n), target_h, 1n+Nat.add(Nat.add(target_h, 30n), extra_tail))),
    L.is_reorg_misplaced(M.Reorg.check(True{}, True{}, Nat.add(target_h, Nat.add(31n, over)), target_h, 1n+Nat.add(Nat.add(target_h, Nat.add(31n, over)), extra_tail))),
    reorg_check_30(target_h, extra_tail),
    reorg_check_31(target_h, over, extra_tail)
  )

def reorg_eq_inconclusive(+target_h: Nat, +d: Nat, ok_depth: {Nat.is_le(d, 30n) == True{} : Bool}) -> {L.is_reorg_inconclusive(M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, Nat.add(target_h, d))) == True{} : Bool}:
  %Equal.sym(Nat, Nat.sub(Nat.add(target_h, d), target_h), d, nat_sub_add_cancel(target_h, d)) : {L.is_reorg_inconclusive(M.Reorg.check_len(Nat.is_gt(_, 30n), Nat.is_gt(Nat.add(target_h, d), Nat.add(target_h, d)), _)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(d, 30n), False{}, nat_le_gt_false(d, 30n, ok_depth)) : {L.is_reorg_inconclusive(M.Reorg.check_len(_, Nat.is_gt(Nat.add(target_h, d), Nat.add(target_h, d)), d)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(Nat.add(target_h, d), Nat.add(target_h, d)), False{}, nat_gt_self_false(Nat.add(target_h, d))) : {L.is_reorg_inconclusive(M.Reorg.check_len(False{}, _, d)) == True{} : Bool}
  {==}

def reorg_shorter_inconclusive(+target_h: Nat, +d: Nat, ok_depth: {Nat.is_le(d, 30n) == True{} : Bool}) -> {L.is_reorg_inconclusive(M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, target_h)) == True{} : Bool}:
  %Equal.sym(Nat, Nat.sub(Nat.add(target_h, d), target_h), d, nat_sub_add_cancel(target_h, d)) : {L.is_reorg_inconclusive(M.Reorg.check_len(Nat.is_gt(_, 30n), Nat.is_gt(target_h, Nat.add(target_h, d)), _)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(d, 30n), False{}, nat_le_gt_false(d, 30n, ok_depth)) : {L.is_reorg_inconclusive(M.Reorg.check_len(_, Nat.is_gt(target_h, Nat.add(target_h, d)), d)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(target_h, Nat.add(target_h, d)), False{}, nat_lt_add_zero_right(target_h, d)) : {L.is_reorg_inconclusive(M.Reorg.check_len(False{}, _, d)) == True{} : Bool}
  {==}

def reorg_longer_allowed(+target_h: Nat, +d: Nat, +extra: Nat, ok_depth: {Nat.is_le(d, 30n) == True{} : Bool}) -> {L.is_reorg_allowed(d, M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, 1n+Nat.add(Nat.add(target_h, d), extra))) == True{} : Bool}:
  %Equal.sym(Nat, Nat.sub(Nat.add(target_h, d), target_h), d, nat_sub_add_cancel(target_h, d)) : {L.is_reorg_allowed(d, M.Reorg.check_len(Nat.is_gt(_, 30n), Nat.is_gt(1n+Nat.add(Nat.add(target_h, d), extra), Nat.add(target_h, d)), _)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(d, 30n), False{}, nat_le_gt_false(d, 30n, ok_depth)) : {L.is_reorg_allowed(d, M.Reorg.check_len(_, Nat.is_gt(1n+Nat.add(Nat.add(target_h, d), extra), Nat.add(target_h, d)), d)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(1n+Nat.add(Nat.add(target_h, d), extra), Nat.add(target_h, d)), True{}, nat_gt_add_succ(Nat.add(target_h, d), extra)) : {L.is_reorg_allowed(d, M.Reorg.check_len(False{}, _, d)) == True{} : Bool}
  nat_eq_refl(d)

def L.reorg_requires_strictly_longer_sidechain(target_h, d, extra, ok_depth):
  bool_and_intro(
    L.is_reorg_inconclusive(M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, Nat.add(target_h, d))),
    Bool.and(
      L.is_reorg_inconclusive(M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, target_h)),
      L.is_reorg_allowed(d, M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, 1n+Nat.add(Nat.add(target_h, d), extra)))
    ),
    reorg_eq_inconclusive(target_h, d, ok_depth),
    bool_and_intro(
      L.is_reorg_inconclusive(M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, target_h)),
      L.is_reorg_allowed(d, M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, 1n+Nat.add(Nat.add(target_h, d), extra))),
      reorg_shorter_inconclusive(target_h, d, ok_depth),
      reorg_longer_allowed(target_h, d, extra, ok_depth)
    )
  )

def reorg_after_fail_case(+target_h: Nat, +removed_len: Nat, +committed: Nat, +gt: Bool, +hgt: {Nat.is_gt(committed, removed_len) == gt : Bool}) -> {L.check_reorg_after_fail(target_h, removed_len, committed, M.Reorg.after_failure.go(gt, target_h, removed_len, committed)) == True{} : Bool}:
  match gt:
    case True{}:
      %Equal.sym(Bool, Nat.is_gt(committed, removed_len), True{}, hgt) : {L.check_reorg_after_fail.go(_, M.ReorgKeptPrefix{Nat.add(target_h, committed)}, target_h, removed_len, committed) == True{} : Bool}
      bool_and_intro(
        Nat.is_eq(Nat.add(target_h, committed), Nat.add(target_h, committed)),
        Nat.is_gt(Nat.add(target_h, committed), Nat.add(target_h, removed_len)),
        nat_eq_refl(Nat.add(target_h, committed)),
        (
          %Equal.sym(Bool, Nat.is_gt(Nat.add(target_h, committed), Nat.add(target_h, removed_len)), Nat.is_gt(committed, removed_len), nat_gt_add_left(target_h, committed, removed_len)) : {_ == True{} : Bool}
          hgt
        )
      )
    case False{}:
      %Equal.sym(Bool, Nat.is_gt(committed, removed_len), False{}, hgt) : {L.check_reorg_after_fail.go(_, M.ReorgRestored{Nat.add(target_h, removed_len)}, target_h, removed_len, committed) == True{} : Bool}
      nat_eq_refl(Nat.add(target_h, removed_len))

def L.reorg_mid_batch_failure_restores_iff_committed_le_removed(target_h, removed_len, committed):
  reorg_after_fail_case(target_h, removed_len, committed, Nat.is_gt(committed, removed_len), {==})

def L.import_deferred_commits_prefix_nonblocking_no_penalty(base_h, prefix_len, peer, until):
  bool_and_intro(
    Bool.and(Nat.is_eq(Nat.add(base_h, prefix_len), Nat.add(base_h, prefix_len)), True{}),
    Bool.and(True{}, Bool.and(Nat.is_eq(peer, peer), Bool.and(Nat.is_eq(until, until), Nat.is_eq(Nat.add(base_h, prefix_len), Nat.add(base_h, prefix_len))))),
    bool_and_intro(Nat.is_eq(Nat.add(base_h, prefix_len), Nat.add(base_h, prefix_len)), True{}, nat_eq_refl(Nat.add(base_h, prefix_len)), {==}),
    bool_and_intro(
      True{},
      Bool.and(Nat.is_eq(peer, peer), Bool.and(Nat.is_eq(until, until), Nat.is_eq(Nat.add(base_h, prefix_len), Nat.add(base_h, prefix_len)))),
      {==},
      bool_and_intro(
        Nat.is_eq(peer, peer),
        Bool.and(Nat.is_eq(until, until), Nat.is_eq(Nat.add(base_h, prefix_len), Nat.add(base_h, prefix_len))),
        nat_eq_refl(peer),
        bool_and_intro(
          Nat.is_eq(until, until),
          Nat.is_eq(Nat.add(base_h, prefix_len), Nat.add(base_h, prefix_len)),
          nat_eq_refl(until),
          nat_eq_refl(Nat.add(base_h, prefix_len))
        )
      )
    )
  )

# =============================================================================
# S5 Proofs (Laws 18-19)
# =============================================================================

# The bucket after a charge holds what the law says it holds.
def holds_same(+credit: Nat, +debt: Nat, +part: Nat) -> {L.holds(M.Bucket{credit, debt, part}, credit, debt, part) == True{} : Bool}:
  bool_and_intro(Nat.is_eq(Nat.add(credit, debt), Nat.add(credit, debt)), Nat.is_eq(part, part), nat_eq_refl(Nat.add(credit, debt)), nat_eq_refl(part))

def gt_is_not_le(+a: Nat, +b: Nat) -> {Nat.is_gt(a, b) == Bool.not(Nat.is_le(a, b)) : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+_:
      {==}
    case 1n+_ 0n:
      {==}
    case 1n+ap 1n+bp:
      gt_is_not_le(ap, bp)

def lt_from_succ_le(+a: Nat, +b: Nat, h: {Nat.is_le(1n+a, b) == True{} : Bool}) -> {Nat.is_lt(a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      h
    case 0n 1n+_:
      {==}
    case 1n+_ 0n:
      h
    case 1n+ap 1n+bp:
      lt_from_succ_le(ap, bp, h)

def lt_from_le(+a: Nat, +b: Nat, h: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_lt(a, 1n+b) == True{} : Bool}:
  lt_from_succ_le(a, 1n+b, h)

def not_ge_to_not_eq(+a: Nat, +b: Nat, h: {Nat.is_ge(a, b) == False{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      h
    case 0n 1n+_:
      {==}
    case 1n+_ 0n:
      {==}
    case 1n+ap 1n+bp:
      not_ge_to_not_eq(ap, bp, h)

def add_sub_same(+a: Nat, +b: Nat, h: {Nat.is_le(b, a) == True{} : Bool}) -> {Nat.add(b, Nat.sub(a, b)) == a : Nat}:
  match a b:
    case _ 0n:
      A.sub_zero(a)
    case 0n 1n+bp:
      Empty.absurd({1n+Nat.add(bp, 0n) == 0n : Nat}, N.false_is_not_true(h))
    case 1n+ap 1n+bp:
      Equal.cong(Nat, Nat, x => 1n+x, Nat.add(bp, Nat.sub(ap, bp)), ap, add_sub_same(ap, bp, h))

def sub_positive(+a: Nat, +b: Nat, h: {Nat.is_le(1n+b, a) == True{} : Bool}) -> {Nat.is_le(1n, Nat.sub(a, b)) == True{} : Bool}:
  match a b:
    case 0n _:
      h
    case 1n+ap 0n:
      h
    case 1n+ap 1n+bp:
      sub_positive(ap, bp, h)

def le_from_eq_left(+a: Nat, +b: Nat, +c: Nat, e: {a == b : Nat}, h: {Nat.is_le(a, c) == True{} : Bool}) -> {Nat.is_le(b, c) == True{} : Bool}:
  %e : {Nat.is_le(_, c) == True{} : Bool}
  h

def le_from_eq_right(+a: Nat, +b: Nat, +c: Nat, e: {b == c : Nat}, h: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_le(a, c) == True{} : Bool}:
  %e : {Nat.is_le(a, _) == True{} : Bool}
  h

def mul_one(+a: Nat) -> {Nat.mul(a, 1n) == a : Nat}:
  %A.mul_comm(1n, a) : {_ == a : Nat}
  N.add_zero(a)

def mul_assoc(+a: Nat, +b: Nat, +c: Nat) -> {Nat.mul(Nat.mul(a, b), c) == Nat.mul(a, Nat.mul(b, c)) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      %Equal.sym(Nat, Nat.mul(Nat.add(b, Nat.mul(ap, b)), c), Nat.add(Nat.mul(b, c), Nat.mul(Nat.mul(ap, b), c)), A.mul_add_distr_r(b, Nat.mul(ap, b), c)) : {_ == Nat.add(Nat.mul(b, c), Nat.mul(ap, Nat.mul(b, c))) : Nat}
      Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(b, c), x), Nat.mul(Nat.mul(ap, b), c), Nat.mul(ap, Nat.mul(b, c)), mul_assoc(ap, b, c))

# (4 * a) * b == (4 * b) * a
def four_swap(+a: Nat, +b: Nat) -> {Nat.mul(Nat.mul(4n, a), b) == Nat.mul(Nat.mul(4n, b), a) : Nat}:
  %Equal.sym(Nat, Nat.mul(Nat.mul(4n, a), b), Nat.mul(4n, Nat.mul(a, b)), mul_assoc(4n, a, b)) : {_ == Nat.mul(Nat.mul(4n, b), a) : Nat}
  %Equal.sym(Nat, Nat.mul(Nat.mul(4n, b), a), Nat.mul(4n, Nat.mul(b, a)), mul_assoc(4n, b, a)) : {Nat.mul(4n, Nat.mul(a, b)) == _ : Nat}
  Equal.cong(Nat, Nat, x => Nat.mul(4n, x), Nat.mul(a, b), Nat.mul(b, a), A.mul_comm(a, b))

# -----------------------------------------------------------------------------
# Law 18: charges and misses
# -----------------------------------------------------------------------------

# The lookups and the misses together: (debt + n * 1) + n * 7 == debt + n * 8.
def misses_sum(+debt: Nat, +n: Nat) -> {Nat.add(Nat.add(debt, Nat.mul(n, 1n)), Nat.mul(n, 7n)) == Nat.add(debt, Nat.mul(n, 8n)) : Nat}:
  %Equal.sym(Nat, Nat.add(Nat.add(debt, Nat.mul(n, 1n)), Nat.mul(n, 7n)), Nat.add(debt, Nat.add(Nat.mul(n, 1n), Nat.mul(n, 7n))), N.add_assoc(debt, Nat.mul(n, 1n), Nat.mul(n, 7n))) : {_ == Nat.add(debt, Nat.mul(n, 8n)) : Nat}
  Equal.cong(Nat, Nat, x => Nat.add(debt, x), Nat.add(Nat.mul(n, 1n), Nat.mul(n, 7n)), Nat.mul(n, 8n), Equal.sym(Nat, Nat.mul(n, 8n), Nat.add(Nat.mul(n, 1n), Nat.mul(n, 7n)), A.mul_add_distr_l(n, 1n, 7n)))

def misses_settled(
  +covered: Bool, +credit: Nat, +debt: Nat, +part: Nat, +n: Nat, +max_debt: Nat,
  +h: {Nat.is_le(Nat.add(debt, Nat.mul(n, 8n)), Nat.add(credit, max_debt)) == covered : Bool}
) -> {L.check_charge(M.Bucket{credit, debt, part}, Nat.mul(n, 8n), max_debt, M.Budget.charge.go(covered, credit, Nat.add(debt, Nat.mul(n, 1n)), part, Nat.mul(n, 7n), max_debt)) == True{} : Bool}:
  match covered:
    case True{}:
      %Equal.sym(Bool, Nat.is_le(Nat.add(debt, Nat.mul(n, 8n)), Nat.add(credit, max_debt)), True{}, h) : {Bool.and(L.bool_eq(True{}, _), L.check_paid.go(_, credit, debt, part, Nat.mul(n, 8n), max_debt, M.Bucket{credit, Nat.add(Nat.add(debt, Nat.mul(n, 1n)), Nat.mul(n, 7n)), part})) == True{} : Bool}
      %Equal.sym(Nat, Nat.add(Nat.add(debt, Nat.mul(n, 1n)), Nat.mul(n, 7n)), Nat.add(debt, Nat.mul(n, 8n)), misses_sum(debt, n)) : {L.holds(M.Bucket{credit, _, part}, credit, Nat.add(debt, Nat.mul(n, 8n)), part) == True{} : Bool}
      holds_same(credit, Nat.add(debt, Nat.mul(n, 8n)), part)
    case False{}:
      %Equal.sym(Bool, Nat.is_le(Nat.add(debt, Nat.mul(n, 8n)), Nat.add(credit, max_debt)), False{}, h) : {Bool.and(L.bool_eq(False{}, _), L.check_paid.go(_, credit, debt, part, Nat.mul(n, 8n), max_debt, M.Bucket{0n, max_debt, part})) == True{} : Bool}
      holds_same(0n, max_debt, part)

# What the lookups alone do not cover, the misses do not cover either.
def misses_uncovered(+covered: Bool, +debt: Nat, +n: Nat, +limit: Nat, no: {Nat.is_le(Nat.add(debt, Nat.mul(n, 1n)), limit) == False{} : Bool}, +h: {Nat.is_le(Nat.add(debt, Nat.mul(n, 8n)), limit) == covered : Bool}) -> {covered == False{} : Bool}:
  match covered:
    case False{}:
      {==}
    case True{}:
      +lookups = Nat.add(debt, Nat.mul(n, 1n))
      +misses = Nat.add(debt, Nat.mul(n, 8n))
      +more = le_from_eq_right(lookups, Nat.add(lookups, Nat.mul(n, 7n)), misses, misses_sum(debt, n), A.le_add_r(lookups, Nat.mul(n, 7n)))
      +one_le_eight = A.le_trans(lookups, misses, limit, more, h)
      Equal.trans(Bool, True{}, Nat.is_le(Nat.add(debt, Nat.mul(n, 1n)), limit), False{}, Equal.sym(Bool, Nat.is_le(Nat.add(debt, Nat.mul(n, 1n)), limit), True{}, one_le_eight), no)

def misses_check.go(
  +looked_up: Bool, +credit: Nat, +debt: Nat, +part: Nat, +n: Nat, +max_debt: Nat,
  +h: {Nat.is_le(Nat.add(debt, Nat.mul(n, 1n)), Nat.add(credit, max_debt)) == looked_up : Bool}
) -> {L.check_charge(M.Bucket{credit, debt, part}, Nat.mul(n, 8n), max_debt, M.Budget.look_up_misses.settle(M.Budget.charge.go(looked_up, credit, debt, part, Nat.mul(n, 1n), max_debt), n, max_debt)) == True{} : Bool}:
  match looked_up:
    case True{}:
      %Equal.sym(Nat, Nat.add(Nat.add(debt, Nat.mul(n, 1n)), Nat.mul(n, 7n)), Nat.add(debt, Nat.mul(n, 8n)), misses_sum(debt, n)) : {L.check_charge(M.Bucket{credit, debt, part}, Nat.mul(n, 8n), max_debt, M.Budget.charge.go(Nat.is_le(_, Nat.add(credit, max_debt)), credit, Nat.add(debt, Nat.mul(n, 1n)), part, Nat.mul(n, 7n), max_debt)) == True{} : Bool}
      misses_settled(Nat.is_le(Nat.add(debt, Nat.mul(n, 8n)), Nat.add(credit, max_debt)), credit, debt, part, n, max_debt, {==})
    case False{}:
      %Equal.sym(Bool, Nat.is_le(Nat.add(debt, Nat.mul(n, 8n)), Nat.add(credit, max_debt)), False{}, misses_uncovered(Nat.is_le(Nat.add(debt, Nat.mul(n, 8n)), Nat.add(credit, max_debt)), debt, n, Nat.add(credit, max_debt), h, {==})) : {Bool.and(L.bool_eq(False{}, _), L.check_paid.go(_, credit, debt, part, Nat.mul(n, 8n), max_debt, M.Bucket{0n, max_debt, part})) == True{} : Bool}
      holds_same(0n, max_debt, part)

def misses_check(+b: M.Bucket, +n: Nat, +max_debt: Nat) -> {L.check_charge(b, Nat.mul(n, 8n), max_debt, M.Budget.look_up_misses(b, n, max_debt)) == True{} : Bool}:
  match b:
    case M.Bucket{credit, debt, part}:
      misses_check.go(Nat.is_le(Nat.add(debt, Nat.mul(n, 1n)), Nat.add(credit, max_debt)), credit, debt, part, n, max_debt, {==})

# -----------------------------------------------------------------------------
# Law 18: what time refills
# -----------------------------------------------------------------------------

# In parts of a token: the whole tokens refilled and the rest are everything that came in.
def refilled_parts(+c: Nat, +d: Nat, +parts: Nat, +tick: Nat) -> {Nat.add(Nat.mul(Nat.add(Nat.add(c, Nat.div(parts, 1n+tick)), d), 1n+tick), Nat.mod(parts, 1n+tick)) == Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts) : Nat}:
  +w = Nat.div(parts, 1n+tick)
  +r = Nat.mod(parts, 1n+tick)
  %Equal.sym(Nat, Nat.add(Nat.add(c, w), d), Nat.add(Nat.add(c, d), w), N.add_swap(c, w, d)) : {Nat.add(Nat.mul(_, 1n+tick), r) == Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts) : Nat}
  %Equal.sym(Nat, Nat.mul(Nat.add(Nat.add(c, d), w), 1n+tick), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), Nat.mul(w, 1n+tick)), A.mul_add_distr_r(Nat.add(c, d), w, 1n+tick)) : {Nat.add(_, r) == Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts) : Nat}
  %Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), Nat.mul(w, 1n+tick)), r), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), Nat.add(Nat.mul(w, 1n+tick), r)), N.add_assoc(Nat.mul(Nat.add(c, d), 1n+tick), Nat.mul(w, 1n+tick), r)) : {_ == Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts) : Nat}
  Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), x), Nat.add(Nat.mul(w, 1n+tick), r), parts, A.divmod_spec(parts, tick))

# A full bucket holds no more than what came in.
def full_holds_no_more(+c: Nat, +d: Nat, +cap: Nat, +parts: Nat, +tick: Nat, h: {Nat.is_le(cap, Nat.add(c, Nat.div(parts, 1n+tick))) == True{} : Bool}) -> {Nat.is_le(Nat.add(Nat.mul(Nat.add(cap, d), 1n+tick), 0n), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts)) == True{} : Bool}:
  +w = Nat.div(parts, 1n+tick)
  %refilled_parts(c, d, parts, tick) : {Nat.is_le(Nat.add(Nat.mul(Nat.add(cap, d), 1n+tick), 0n), _) == True{} : Bool}
  A.le_add_mono(
    Nat.mul(Nat.add(cap, d), 1n+tick), Nat.mul(Nat.add(Nat.add(c, w), d), 1n+tick), 0n, Nat.mod(parts, 1n+tick),
    A.le_mul_mono_r(Nat.add(cap, d), Nat.add(Nat.add(c, w), d), 1n+tick, A.le_add_mono(cap, Nat.add(c, w), d, d, h, nat_le_refl(d))),
    A.le_zero(Nat.mod(parts, 1n+tick))
  )

def elapsed_full(
  +c: Nat, +d: Nat, +p: Nat, +ticks: Nat, +rate: Nat, +burst: Nat, +tick: Nat,
  h: {Nat.is_le(Nat.add(d, burst), Nat.add(c, Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick))) == True{} : Bool}
) -> {L.check_elapsed(M.Bucket{c, d, p}, ticks, rate, burst, 1n+tick, M.Bucket{Nat.add(d, burst), d, M.Budget.elapse.part(Nat.is_ge(Nat.add(d, burst), Nat.add(d, burst)), Nat.mod(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick))}) == True{} : Bool}:
  +cap = Nat.add(d, burst)
  +parts = Nat.add(p, Nat.mul(ticks, rate))
  %Equal.sym(Bool, Nat.is_ge(cap, cap), True{}, Nat.ge_refl(cap)) : {L.check_elapsed(M.Bucket{c, d, p}, ticks, rate, burst, 1n+tick, M.Bucket{cap, d, M.Budget.elapse.part(_, Nat.mod(parts, 1n+tick))}) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_eq(cap, cap), True{}, nat_eq_refl(cap)) : {L.check_elapsed.go(_, Nat.is_le(cap, cap), 0n, 1n+tick, Nat.add(Nat.mul(Nat.add(cap, d), 1n+tick), 0n), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts)) == True{} : Bool}
  full_holds_no_more(c, d, cap, parts, tick, h)

def elapsed_partly(
  +full: Bool, +c: Nat, +d: Nat, +p: Nat, +ticks: Nat, +rate: Nat, +burst: Nat, +tick: Nat,
  +le: {Nat.is_le(Nat.add(c, Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)), Nat.add(d, burst)) == True{} : Bool},
  +h: {Nat.is_ge(Nat.add(c, Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)), Nat.add(d, burst)) == full : Bool}
) -> {L.check_elapsed(M.Bucket{c, d, p}, ticks, rate, burst, 1n+tick, M.Bucket{Nat.add(c, Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)), d, M.Budget.elapse.part(full, Nat.mod(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick))}) == True{} : Bool}:
  match full:
    case True{}:
      +cap = Nat.add(d, burst)
      +parts = Nat.add(p, Nat.mul(ticks, rate))
      +w = Nat.div(parts, 1n+tick)
      +ge = Equal.trans(Bool, Nat.is_le(cap, Nat.add(c, w)), Nat.is_ge(Nat.add(c, w), cap), True{}, Equal.sym(Bool, Nat.is_ge(Nat.add(c, w), cap), Nat.is_le(cap, Nat.add(c, w)), A.cmp_swap_le_ge(Nat.add(c, w), cap)), h)
      +same = A.le_antisym(Nat.add(c, w), cap, le, ge)
      %Equal.sym(Nat, Nat.add(c, w), cap, same) : {L.check_elapsed(M.Bucket{c, d, p}, ticks, rate, burst, 1n+tick, M.Bucket{_, d, 0n}) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_eq(cap, cap), True{}, nat_eq_refl(cap)) : {L.check_elapsed.go(_, Nat.is_le(cap, cap), 0n, 1n+tick, Nat.add(Nat.mul(Nat.add(cap, d), 1n+tick), 0n), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts)) == True{} : Bool}
      full_holds_no_more(c, d, cap, parts, tick, ge)
    case False{}:
      +cap = Nat.add(d, burst)
      +parts = Nat.add(p, Nat.mul(ticks, rate))
      +w = Nat.div(parts, 1n+tick)
      %Equal.sym(Bool, Nat.is_eq(Nat.add(c, w), cap), False{}, not_ge_to_not_eq(Nat.add(c, w), cap, h)) : {L.check_elapsed.go(_, Nat.is_le(Nat.add(c, w), cap), Nat.mod(parts, 1n+tick), 1n+tick, Nat.add(Nat.mul(Nat.add(Nat.add(c, w), d), 1n+tick), Nat.mod(parts, 1n+tick)), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts)) == True{} : Bool}
      %Equal.sym(Nat, Nat.add(Nat.mul(Nat.add(Nat.add(c, w), d), 1n+tick), Nat.mod(parts, 1n+tick)), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts), refilled_parts(c, d, parts, tick)) : {Bool.and(Nat.is_le(Nat.add(c, w), cap), Bool.and(Nat.is_lt(Nat.mod(parts, 1n+tick), 1n+tick), Nat.is_eq(_, Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts)))) == True{} : Bool}
      bool_and_intro(
        Nat.is_le(Nat.add(c, w), cap),
        Bool.and(Nat.is_lt(Nat.mod(parts, 1n+tick), 1n+tick), Nat.is_eq(Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts))),
        le,
        bool_and_intro(
          Nat.is_lt(Nat.mod(parts, 1n+tick), 1n+tick),
          Nat.is_eq(Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts), Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts)),
          lt_from_le(Nat.mod(parts, 1n+tick), tick, A.mod_le_pred(parts, tick)),
          nat_eq_refl(Nat.add(Nat.mul(Nat.add(c, d), 1n+tick), parts))
        )
      )

def elapsed_check.go(
  +below: Bool, +c: Nat, +d: Nat, +p: Nat, +ticks: Nat, +rate: Nat, +burst: Nat, +tick: Nat,
  +h: {Nat.is_le(Nat.add(c, Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)), Nat.add(d, burst)) == below : Bool}
) -> {L.check_elapsed(M.Bucket{c, d, p}, ticks, rate, burst, 1n+tick, M.Bucket{M.Budget.min.go(below, Nat.add(c, Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)), Nat.add(d, burst)), d, M.Budget.elapse.part(Nat.is_ge(M.Budget.min.go(below, Nat.add(c, Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)), Nat.add(d, burst)), Nat.add(d, burst)), Nat.mod(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick))}) == True{} : Bool}:
  match below:
    case True{}:
      +w = Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)
      elapsed_partly(Nat.is_ge(Nat.add(c, w), Nat.add(d, burst)), c, d, p, ticks, rate, burst, tick, h, {==})
    case False{}:
      +w = Nat.div(Nat.add(p, Nat.mul(ticks, rate)), 1n+tick)
      elapsed_full(c, d, p, ticks, rate, burst, tick, A.le_trans(Nat.add(d, burst), 1n+Nat.add(d, burst), Nat.add(c, w), A.le_succ(Nat.add(d, burst)), A.le_false_to_succ_le(Nat.add(c, w), Nat.add(d, burst), h)))

def elapsed_check(+b: M.Bucket, +ticks: Nat, +rate: Nat, +burst: Nat, +tick: Nat) -> {L.check_elapsed(b, ticks, rate, burst, 1n+tick, M.Budget.elapse(b, ticks, rate, burst, 1n+tick)) == True{} : Bool}:
  match b:
    case M.Bucket{c, d, p}:
      +parts = Nat.add(p, Nat.mul(ticks, rate))
      +w = Nat.div(parts, 1n+tick)
      +r = Nat.mod(parts, 1n+tick)
      +cap = Nat.add(d, burst)
      %Equal.sym(Nat, Nat.mul(w, 1n), w, mul_one(w)) : {L.check_elapsed(M.Bucket{c, d, p}, ticks, rate, burst, 1n+tick, M.Bucket{M.Budget.min(Nat.add(c, _), cap), d, M.Budget.elapse.part(Nat.is_ge(M.Budget.min(Nat.add(c, _), cap), cap), r)}) == True{} : Bool}
      elapsed_check.go(Nat.is_le(Nat.add(c, w), cap), c, d, p, ticks, rate, burst, tick, {==})

# -----------------------------------------------------------------------------
# Law 18: how long a wait is
# -----------------------------------------------------------------------------

# need / (1 + below), rounded up, is enough.
def round_up_covers(+need: Nat, +below: Nat) -> {Nat.is_le(need, Nat.mul(Nat.div(Nat.add(need, below), 1n+below), 1n+below)) == True{} : Bool}:
  +n = Nat.add(need, below)
  +q = Nat.mul(Nat.div(n, 1n+below), 1n+below)
  A.le_add_cancel_r(need, q, below, le_from_eq_left(Nat.add(q, Nat.mod(n, 1n+below)), n, Nat.add(q, below), A.divmod_spec(n, below), A.le_add_mono(q, q, Nat.mod(n, 1n+below), below, nat_le_refl(q), A.mod_le_pred(n, below))))

# One less is not.
def round_up_least(+need: Nat, +below: Nat, +w: Nat, hw: {Nat.div(Nat.add(need, below), 1n+below) == 1n+w : Nat}) -> {Nat.is_le(1n+Nat.mul(w, 1n+below), need) == True{} : Bool}:
  +n = Nat.add(need, below)
  +whole = le_from_eq_left(Nat.mul(Nat.div(n, 1n+below), 1n+below), Nat.mul(1n+w, 1n+below), n, Equal.cong(Nat, Nat, x => Nat.mul(x, 1n+below), Nat.div(n, 1n+below), 1n+w, hw), A.mul_div_le(n, 1n+below))
  +turned = Equal.cong(Nat, Nat, x => 1n+x, Nat.add(below, Nat.mul(w, 1n+below)), Nat.add(Nat.mul(w, 1n+below), below), N.add_comm(below, Nat.mul(w, 1n+below)))
  A.le_add_cancel_r(1n+Nat.mul(w, 1n+below), need, below, le_from_eq_left(Nat.mul(1n+w, 1n+below), 1n+Nat.add(Nat.mul(w, 1n+below), below), n, turned, whole))

# What 4 seconds refill takes at most 4 seconds to refill.
def wait_in_4s(+ok: Bool, +missing: Nat, +below: Nat, +tick: Nat, +w: Nat, +least: {Nat.is_le(1n+Nat.mul(w, 1n+below), Nat.mul(missing, 1n+tick)) == True{} : Bool}, +in_4s: {Nat.is_le(missing, Nat.mul(4n, 1n+below)) == True{} : Bool}, +h: {Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)) == ok : Bool}) -> {ok == True{} : Bool}:
  match ok:
    case True{}:
      {==}
    case False{}:
      +limit = Nat.mul(4n, 1n+tick)
      +above = A.le_false_to_succ_le(1n+w, limit, h)
      +refilled = le_from_eq_right(Nat.mul(missing, 1n+tick), Nat.mul(Nat.mul(4n, 1n+below), 1n+tick), Nat.mul(limit, 1n+below), four_swap(1n+below, 1n+tick), A.le_mul_mono_r(missing, Nat.mul(4n, 1n+below), 1n+tick, in_4s))
      +most = A.le_trans(1n+Nat.mul(w, 1n+below), Nat.mul(missing, 1n+tick), Nat.mul(limit, 1n+below), least, refilled)
      Empty.absurd({False{} == True{} : Bool}, A.succ_le_self_absurd(Nat.mul(w, 1n+below), A.le_trans(1n+Nat.mul(w, 1n+below), Nat.mul(limit, 1n+below), Nat.mul(w, 1n+below), most, A.le_mul_mono_r(limit, w, 1n+below, above))))

# What 4 seconds do not refill takes longer.
def wait_beyond_4s(+ok: Bool, +missing: Nat, +below: Nat, +tick: Nat, +w: Nat, +enough: {Nat.is_le(Nat.mul(missing, 1n+tick), Nat.mul(1n+w, 1n+below)) == True{} : Bool}, +not_in_4s: {Nat.is_le(missing, Nat.mul(4n, 1n+below)) == False{} : Bool}, +h: {Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)) == ok : Bool}) -> {ok == False{} : Bool}:
  match ok:
    case False{}:
      {==}
    case True{}:
      +limit = Nat.mul(4n, 1n+tick)
      +refill = Nat.mul(4n, 1n+below)
      +more = A.le_mul_mono_r(1n+refill, missing, 1n+tick, A.le_false_to_succ_le(missing, refill, not_in_4s))
      +less = le_from_eq_right(Nat.mul(1n+w, 1n+below), Nat.mul(limit, 1n+below), Nat.mul(refill, 1n+tick), four_swap(1n+tick, 1n+below), A.le_mul_mono_r(1n+w, limit, 1n+below, h))
      +both = A.le_trans(Nat.mul(1n+refill, 1n+tick), Nat.mul(missing, 1n+tick), Nat.mul(refill, 1n+tick), more, A.le_trans(Nat.mul(missing, 1n+tick), Nat.mul(1n+w, 1n+below), Nat.mul(refill, 1n+tick), enough, less))
      Empty.absurd({True{} == False{} : Bool}, A.succ_le_self_absurd(Nat.mul(refill, 1n+tick), A.le_trans(1n+Nat.mul(refill, 1n+tick), Nat.mul(1n+refill, 1n+tick), Nat.mul(refill, 1n+tick), A.le_add_l(tick, Nat.mul(refill, 1n+tick)), both)))

def wait_checks(+credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +below: Nat, +tick: Nat, +w: Nat,
  +enough: {Nat.is_le(Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick), Nat.mul(1n+w, 1n+below)) == True{} : Bool},
  +least: {Nat.is_le(1n+Nat.mul(w, 1n+below), Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick)) == True{} : Bool},
  +in_time: {Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)) == True{} : Bool}
) -> {L.check_wait(M.Bucket{credit, debt, part}, cost, 1n+below, 1n+tick, 1n+w) == True{} : Bool}:
  +missing = Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick)
  %Equal.sym(Nat, Nat.sub(w, 0n), w, A.sub_zero(w)) : {Bool.and(Bool.and(True{}, Nat.is_le(1n+w, Nat.mul(4n, 1n+tick))), Bool.and(Nat.is_le(missing, Nat.mul(1n+w, 1n+below)), Nat.is_lt(Nat.mul(_, 1n+below), missing))) == True{} : Bool}
  bool_and_intro(
    Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)),
    Bool.and(Nat.is_le(missing, Nat.mul(1n+w, 1n+below)), Nat.is_lt(Nat.mul(w, 1n+below), missing)),
    in_time,
    bool_and_intro(Nat.is_le(missing, Nat.mul(1n+w, 1n+below)), Nat.is_lt(Nat.mul(w, 1n+below), missing), enough, lt_from_succ_le(Nat.mul(w, 1n+below), missing, least))
  )

# After the wait, also one that ends late, the bucket holds what the request costs.
def le_min(+below: Bool, +x: Nat, +a: Nat, +b: Nat, xa: {Nat.is_le(x, a) == True{} : Bool}, xb: {Nat.is_le(x, b) == True{} : Bool}) -> {Nat.is_le(x, M.Budget.min.go(below, a, b)) == True{} : Bool}:
  match below:
    case True{}:
      xa
    case False{}:
      xb

def wait_refills_enough(+credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +burst: Nat, +below: Nat, +tick: Nat, +waited: Nat, +late: Nat,
  +fits: {Nat.is_le(cost, burst) == True{} : Bool},
  +short: {Nat.is_le(credit, Nat.add(debt, cost)) == True{} : Bool},
  +enough: {Nat.is_le(Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick), Nat.mul(waited, 1n+below)) == True{} : Bool}
) -> {Nat.is_le(Nat.add(debt, cost), M.Budget.refill(credit, Nat.div(Nat.add(part, Nat.mul(Nat.add(waited, late), 1n+below)), 1n+tick), 1n, Nat.add(debt, burst))) == True{} : Bool}:
  +owed = Nat.add(debt, cost)
  +missing = Nat.sub(owed, credit)
  +time = Nat.mul(Nat.add(waited, late), 1n+below)
  +parts = Nat.add(part, time)
  +whole = Nat.div(parts, 1n+tick)
  +came = A.le_trans(Nat.mul(missing, 1n+tick), Nat.mul(waited, 1n+below), parts, enough, A.le_trans(Nat.mul(waited, 1n+below), time, parts, A.le_mul_mono_r(waited, Nat.add(waited, late), 1n+below, A.le_add_r(waited, late)), A.le_add_l(part, time)))
  +tokens = le_from_eq_left(Nat.div(Nat.mul(missing, 1n+tick), 1n+tick), missing, whole, A.div_mul_cancel_r(missing, tick), A.div_mono_dividend(Nat.mul(missing, 1n+tick), parts, 1n+tick, came))
  +paid = le_from_eq_left(Nat.add(credit, missing), owed, Nat.add(credit, whole), add_sub_same(owed, credit, short), A.le_add_mono(credit, credit, missing, whole, nat_le_refl(credit), tokens))
  %Equal.sym(Nat, Nat.mul(whole, 1n), whole, mul_one(whole)) : {Nat.is_le(owed, M.Budget.min(Nat.add(credit, _), Nat.add(debt, burst))) == True{} : Bool}
  le_min(Nat.is_le(Nat.add(credit, whole), Nat.add(debt, burst)), owed, Nat.add(credit, whole), Nat.add(debt, burst), paid, A.le_add_mono(debt, debt, cost, burst, nat_le_refl(debt), fits))

# -----------------------------------------------------------------------------
# Law 18: every way an admission ends
# -----------------------------------------------------------------------------

def refused_never(+covered: Bool, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +rate: Nat, +burst: Nat, +max_debt: Nat, +second: Nat, +late: Nat,
  +h: {Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)) == covered : Bool}
) -> {L.check_admission.go(L.Refuse{}, M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, second, late, M.Budget.admit.never(M.Budget.charge.go(covered, credit, debt, part, cost, max_debt))) == True{} : Bool}:
  match covered:
    case True{}:
      %Equal.sym(Bool, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), True{}, h) : {L.check_paid.go(_, credit, debt, part, cost, max_debt, M.Bucket{credit, Nat.add(debt, cost), part}) == True{} : Bool}
      holds_same(credit, Nat.add(debt, cost), part)
    case False{}:
      %Equal.sym(Bool, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), False{}, h) : {L.check_paid.go(_, credit, debt, part, cost, max_debt, M.Bucket{0n, max_debt, part}) == True{} : Bool}
      holds_same(0n, max_debt, part)

# Charged without a wait: served if the debt allows it, and refused if not.
def charged_at_once(+covered: Bool, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +rate: Nat, +burst: Nat, +max_debt: Nat, +second: Nat, +late: Nat,
  +h: {Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)) == covered : Bool}
) -> {L.check_admission.go(L.verdict.beyond_4s(True{}, covered), M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, second, late, M.Budget.admit.charged(0n, M.Budget.charge.go(covered, credit, debt, part, cost, max_debt))) == True{} : Bool}:
  match covered:
    case True{}:
      %Equal.sym(Bool, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), True{}, h) : {L.check_paid.go(_, credit, debt, part, cost, max_debt, M.Bucket{credit, Nat.add(debt, cost), part}) == True{} : Bool}
      holds_same(credit, Nat.add(debt, cost), part)
    case False{}:
      %Equal.sym(Bool, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), False{}, h) : {L.check_paid.go(_, credit, debt, part, cost, max_debt, M.Bucket{0n, max_debt, part}) == True{} : Bool}
      holds_same(0n, max_debt, part)

def served_at_once(+credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +rate: Nat, +burst: Nat, +max_debt: Nat, +second: Nat, +late: Nat,
  +there: {Nat.is_le(Nat.add(debt, cost), credit) == True{} : Bool}
) -> {L.check_admission.go(L.AtOnce{}, M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, second, late, M.Budget.admit.charged(0n, M.Budget.charge.go(Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), credit, debt, part, cost, max_debt))) == True{} : Bool}:
  +covered = A.le_trans(Nat.add(debt, cost), credit, Nat.add(credit, max_debt), there, A.le_add_r(credit, max_debt))
  %Equal.sym(Bool, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), True{}, covered) : {L.check_admission.go(L.AtOnce{}, M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, second, late, M.Budget.admit.charged(0n, M.Budget.charge.go(_, credit, debt, part, cost, max_debt))) == True{} : Bool}
  charged_at_once(True{}, credit, debt, part, cost, rate, burst, max_debt, second, late, covered)

def served_after_wait(+credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +below: Nat, +burst: Nat, +max_debt: Nat, +tick: Nat, +late: Nat, +w: Nat,
  +fits: {Nat.is_le(cost, burst) == True{} : Bool},
  +short: {Nat.is_le(credit, Nat.add(debt, cost)) == True{} : Bool},
  +enough: {Nat.is_le(Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick), Nat.mul(1n+w, 1n+below)) == True{} : Bool},
  +least: {Nat.is_le(1n+Nat.mul(w, 1n+below), Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick)) == True{} : Bool},
  +in_time: {Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)) == True{} : Bool}
) -> {L.check_admission.go(L.Paced{}, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late, M.Budget.admit.charged(1n+w, M.Budget.charge(M.Budget.elapse(M.Bucket{credit, debt, part}, Nat.add(1n+w, late), 1n+below, burst, 1n+tick), cost, max_debt))) == True{} : Bool}:
  +owed = Nat.add(debt, cost)
  +parts = Nat.add(part, Nat.mul(Nat.add(1n+w, late), 1n+below))
  +filled = M.Budget.refill(credit, Nat.div(parts, 1n+tick), 1n, Nat.add(debt, burst))
  +rest = M.Budget.elapse.part(Nat.is_ge(filled, Nat.add(debt, burst)), Nat.mod(parts, 1n+tick))
  +there = wait_refills_enough(credit, debt, part, cost, burst, below, tick, 1n+w, late, fits, short, enough)
  +covered = A.le_trans(owed, filled, Nat.add(filled, max_debt), there, A.le_add_r(filled, max_debt))
  %Equal.sym(Bool, Nat.is_le(owed, Nat.add(filled, max_debt)), True{}, covered) : {L.check_admission.go(L.Paced{}, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late, M.Budget.admit.charged(1n+w, M.Budget.charge.go(_, filled, debt, rest, cost, max_debt))) == True{} : Bool}
  bool_and_intro(
    L.check_wait(M.Bucket{credit, debt, part}, cost, 1n+below, 1n+tick, 1n+w),
    Bool.and(Nat.is_le(owed, filled), L.holds(M.Bucket{filled, owed, rest}, filled, owed, rest)),
    wait_checks(credit, debt, part, cost, below, tick, w, enough, least, in_time),
    bool_and_intro(Nat.is_le(owed, filled), L.holds(M.Bucket{filled, owed, rest}, filled, owed, rest), there, holds_same(filled, owed, rest))
  )

# The balance is short and tokens are refilled: wait, or run into debt.
def wait_or_debt(+in_4s: Bool, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +below: Nat, +burst: Nat, +max_debt: Nat, +tick: Nat, +late: Nat, +w: Nat,
  +fits: {Nat.is_le(cost, burst) == True{} : Bool},
  +short: {Nat.is_le(credit, Nat.add(debt, cost)) == True{} : Bool},
  +enough: {Nat.is_le(Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick), Nat.mul(1n+w, 1n+below)) == True{} : Bool},
  +least: {Nat.is_le(1n+Nat.mul(w, 1n+below), Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick)) == True{} : Bool},
  +h: {Nat.is_le(Nat.sub(Nat.add(debt, cost), credit), Nat.mul(4n, 1n+below)) == in_4s : Bool}
) -> {L.check_admission.go(L.verdict.go(True{}, False{}, in_4s, True{}, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))), M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late, M.Budget.admit.short(Nat.is_gt(1n+w, Nat.mul(4n, 1n+tick)), 1n+w, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late)) == True{} : Bool}:
  match in_4s:
    case True{}:
      +in_time = wait_in_4s(Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)), Nat.sub(Nat.add(debt, cost), credit), below, tick, w, least, h, {==})
      +not_long = Equal.trans(Bool, Nat.is_gt(1n+w, Nat.mul(4n, 1n+tick)), Bool.not(Nat.is_le(1n+w, Nat.mul(4n, 1n+tick))), False{}, gt_is_not_le(1n+w, Nat.mul(4n, 1n+tick)), Equal.cong(Bool, Bool, x => Bool.not(x), Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)), True{}, in_time))
      %Equal.sym(Bool, Nat.is_gt(1n+w, Nat.mul(4n, 1n+tick)), False{}, not_long) : {L.check_admission.go(L.Paced{}, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late, M.Budget.admit.short(_, 1n+w, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late)) == True{} : Bool}
      served_after_wait(credit, debt, part, cost, below, burst, max_debt, tick, late, w, fits, short, enough, least, in_time)
    case False{}:
      +late_by = wait_beyond_4s(Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)), Nat.sub(Nat.add(debt, cost), credit), below, tick, w, enough, h, {==})
      +long = Equal.trans(Bool, Nat.is_gt(1n+w, Nat.mul(4n, 1n+tick)), Bool.not(Nat.is_le(1n+w, Nat.mul(4n, 1n+tick))), True{}, gt_is_not_le(1n+w, Nat.mul(4n, 1n+tick)), Equal.cong(Bool, Bool, x => Bool.not(x), Nat.is_le(1n+w, Nat.mul(4n, 1n+tick)), False{}, late_by))
      %Equal.sym(Bool, Nat.is_gt(1n+w, Nat.mul(4n, 1n+tick)), True{}, long) : {L.check_admission.go(L.verdict.beyond_4s(True{}, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))), M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late, M.Budget.admit.short(_, 1n+w, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late)) == True{} : Bool}
      charged_at_once(Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), credit, debt, part, cost, 1n+below, burst, max_debt, 1n+tick, late, {==})

# A missing token takes at least one tick.
def no_wait_absurd(+missing: Nat, +tick: Nat, some: {Nat.is_le(1n, missing) == True{} : Bool}, none: {Nat.is_le(Nat.mul(missing, 1n+tick), 0n) == True{} : Bool}) -> Empty:
  N.false_is_not_true(A.le_trans(1n, Nat.mul(1n, 1n+tick), 0n, A.le_zero(Nat.add(tick, 0n)), A.le_trans(Nat.mul(1n, 1n+tick), Nat.mul(missing, 1n+tick), 0n, A.le_mul_mono_r(1n, missing, 1n+tick, some), none)))

def short_and_refilled(+wait: Nat, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +below: Nat, +burst: Nat, +max_debt: Nat, +tick: Nat, +late: Nat,
  +fits: {Nat.is_le(cost, burst) == True{} : Bool},
  +above: {Nat.is_le(1n+credit, Nat.add(debt, cost)) == True{} : Bool},
  +hw: {Nat.div(Nat.add(Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick), below), 1n+below) == wait : Nat}
) -> {L.check_admission.go(L.verdict.go(True{}, False{}, Nat.is_le(Nat.sub(Nat.add(debt, cost), credit), Nat.mul(4n, 1n+below)), True{}, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))), M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late, M.Budget.admit.go(Some{wait}, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late)) == True{} : Bool}:
  match wait:
    case 0n:
      +missing = Nat.sub(Nat.add(debt, cost), credit)
      +need = Nat.mul(missing, 1n+tick)
      +none = le_from_eq_right(need, Nat.mul(Nat.div(Nat.add(need, below), 1n+below), 1n+below), Nat.mul(0n, 1n+below), Equal.cong(Nat, Nat, x => Nat.mul(x, 1n+below), Nat.div(Nat.add(need, below), 1n+below), 0n, hw), round_up_covers(need, below))
      Empty.absurd({L.check_admission.go(L.verdict.go(True{}, False{}, Nat.is_le(missing, Nat.mul(4n, 1n+below)), True{}, Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))), M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late, M.Budget.admit.go(Some{0n}, M.Bucket{credit, debt, part}, cost, 1n+below, burst, max_debt, 1n+tick, late)) == True{} : Bool}, no_wait_absurd(missing, tick, sub_positive(Nat.add(debt, cost), credit, above), none))
    case 1n+w:
      +missing = Nat.sub(Nat.add(debt, cost), credit)
      +need = Nat.mul(missing, 1n+tick)
      +enough = le_from_eq_right(need, Nat.mul(Nat.div(Nat.add(need, below), 1n+below), 1n+below), Nat.mul(1n+w, 1n+below), Equal.cong(Nat, Nat, x => Nat.mul(x, 1n+below), Nat.div(Nat.add(need, below), 1n+below), 1n+w, hw), round_up_covers(need, below))
      wait_or_debt(Nat.is_le(missing, Nat.mul(4n, 1n+below)), credit, debt, part, cost, below, burst, max_debt, tick, late, w, fits, A.le_trans(credit, 1n+credit, Nat.add(debt, cost), A.le_succ(credit), above), enough, round_up_least(need, below, w, hw), {==})

def one_not_le_zero(+a: Nat, h: {Nat.is_le(1n, a) == True{} : Bool}) -> {Nat.is_le(a, 0n) == False{} : Bool}:
  match a:
    case 0n:
      Equal.sym(Bool, False{}, True{}, h)
    case 1n+_:
      {==}

def short_check(+rate: Nat, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +burst: Nat, +max_debt: Nat, +tick: Nat, +late: Nat,
  +fits: {Nat.is_le(cost, burst) == True{} : Bool},
  +above: {Nat.is_le(1n+credit, Nat.add(debt, cost)) == True{} : Bool}
) -> {L.check_admission.go(L.verdict.go(True{}, False{}, Nat.is_le(Nat.sub(Nat.add(debt, cost), credit), Nat.mul(4n, rate)), Nat.is_lt(0n, rate), Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))), M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, 1n+tick, late, M.Budget.admit.go(M.Budget.wait_needed.missing(rate, Nat.sub(Nat.add(debt, cost), credit), 1n+tick), M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, 1n+tick, late)) == True{} : Bool}:
  match rate:
    case 0n:
      +missing = Nat.sub(Nat.add(debt, cost), credit)
      +covered = Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))
      %Equal.sym(Bool, Nat.is_le(missing, 0n), False{}, one_not_le_zero(missing, sub_positive(Nat.add(debt, cost), credit, above))) : {L.check_admission.go(L.verdict.go(True{}, False{}, _, False{}, covered), M.Bucket{credit, debt, part}, cost, 0n, burst, max_debt, 1n+tick, late, M.Budget.admit.never(M.Budget.charge.go(covered, credit, debt, part, cost, max_debt))) == True{} : Bool}
      refused_never(covered, credit, debt, part, cost, 0n, burst, max_debt, 1n+tick, late, {==})
    case 1n+below:
      short_and_refilled(Nat.div(Nat.add(Nat.mul(Nat.sub(Nat.add(debt, cost), credit), 1n+tick), below), 1n+below), credit, debt, part, cost, below, burst, max_debt, tick, late, fits, above, {==})

def admission_check.go(+fits: Bool, +there: Bool, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +rate: Nat, +burst: Nat, +max_debt: Nat, +tick: Nat, +late: Nat,
  +hf: {Nat.is_le(cost, burst) == fits : Bool},
  +ht: {Nat.is_le(Nat.add(debt, cost), credit) == there : Bool}
) -> {L.check_admission.go(L.verdict.go(fits, there, Nat.is_le(Nat.sub(Nat.add(debt, cost), credit), Nat.mul(4n, rate)), Nat.is_lt(0n, rate), Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))), M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, 1n+tick, late, M.Budget.admit.go(M.Budget.wait_needed.go(fits, there, rate, Nat.sub(Nat.add(debt, cost), credit), 1n+tick), M.Bucket{credit, debt, part}, cost, rate, burst, max_debt, 1n+tick, late)) == True{} : Bool}:
  match fits there:
    case False{} _:
      refused_never(Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), credit, debt, part, cost, rate, burst, max_debt, 1n+tick, late, {==})
    case True{} True{}:
      served_at_once(credit, debt, part, cost, rate, burst, max_debt, 1n+tick, late, ht)
    case True{} False{}:
      short_check(rate, credit, debt, part, cost, burst, max_debt, tick, late, hf, A.le_false_to_succ_le(Nat.add(debt, cost), credit, ht))

def admission_check(+b: M.Bucket, +cost: Nat, +rate: Nat, +burst: Nat, +max_debt: Nat, +tick: Nat, +late: Nat) -> {L.check_admission(b, cost, rate, burst, max_debt, 1n+tick, late, M.Budget.admit(b, cost, rate, burst, max_debt, 1n+tick, late)) == True{} : Bool}:
  match b:
    case M.Bucket{credit, debt, part}:
      admission_check.go(Nat.is_le(cost, burst), Nat.is_le(Nat.add(debt, cost), credit), credit, debt, part, cost, rate, burst, max_debt, tick, late, {==}, {==})

def L.request_budget_miss_costs_8x_paces_up_to_4s_and_bounds_debt(b, idle, cost, misses, late, rate, burst, max_debt, tick):
  +now = M.Budget.elapse(b, idle, rate, burst, 1n+tick)
  +c_miss = L.check_charge(now, Nat.mul(misses, 8n), max_debt, M.Budget.look_up_misses(now, misses, max_debt))
  +c_time = L.check_elapsed(b, idle, rate, burst, 1n+tick, now)
  +c_admit = L.check_admission(now, cost, rate, burst, max_debt, 1n+tick, late, M.Budget.admit(now, cost, rate, burst, max_debt, 1n+tick, late))
  bool_and_intro(c_miss, Bool.and(c_time, c_admit), misses_check(now, misses, max_debt), bool_and_intro(c_time, c_admit, elapsed_check(b, idle, rate, burst, tick), admission_check(now, cost, rate, burst, max_debt, tick, late)))

def L.request_budget_refill_clamped_to_burst_cap(tokens, elapsed, rate, cap):
  nat_min_le_right_go(Nat.add(tokens, Nat.mul(elapsed, rate)), cap, Nat.is_le(Nat.add(tokens, Nat.mul(elapsed, rate)), cap), {==})

# =============================================================================
# S2 Proof (Law 20)
# =============================================================================

def L.stage4b_blames_the_peer_and_remembers_only_what_the_hash_decides(h, mh, clen, ab, mom, post, rest):
  {==}

# =============================================================================
# S6 Proofs (Laws 21-24)
# =============================================================================

def spared(+rej: +List<M.TtlEntry>, +quar: +List<M.TtlEntry>, +mom_hash: Nat, +peer: Nat, +now: Nat) -> {Bool.and(L.bool_eq(M.TtlSet.has(rej, mom_hash, now), M.TtlSet.has(rej, mom_hash, now)), L.bool_eq(M.TtlSet.has(quar, peer, now), M.TtlSet.has(quar, peer, now))) == True{} : Bool}:
  bool_and_intro(
    L.bool_eq(M.TtlSet.has(rej, mom_hash, now), M.TtlSet.has(rej, mom_hash, now)),
    L.bool_eq(M.TtlSet.has(quar, peer, now), M.TtlSet.has(quar, peer, now)),
    bool_eq_refl(M.TtlSet.has(rej, mom_hash, now)),
    bool_eq_refl(M.TtlSet.has(quar, peer, now))
  )

def L.momentum_ahead_of_the_clock_blames_only_a_forger(rej, quar, mom_hash, peer, now, ttl):
  bool_and_intro(
    L.spares_peer_and_hash(M.FailMomentumEarly{}, rej, quar, mom_hash, peer, now, ttl),
    Bool.and(L.quarantines_peer_spares_hash(M.FailClockDependent{}, rej, quar, mom_hash, peer, now, ttl), L.spares_peer_and_hash(M.FailInternalOrStore{}, rej, quar, mom_hash, peer, now, ttl)),
    spared(rej, quar, mom_hash, peer, now),
    bool_and_intro(
      L.quarantines_peer_spares_hash(M.FailClockDependent{}, rej, quar, mom_hash, peer, now, ttl),
      L.spares_peer_and_hash(M.FailInternalOrStore{}, rej, quar, mom_hash, peer, now, ttl),
      bool_and_intro(
        L.bool_eq(M.TtlSet.has(rej, mom_hash, now), M.TtlSet.has(rej, mom_hash, now)),
        M.TtlSet.has(M.TtlSet.add(quar, peer, now, 1n+ttl), peer, now),
        bool_eq_refl(M.TtlSet.has(rej, mom_hash, now)),
        ttl_add_has_now(quar, peer, now, ttl)
      ),
      spared(rej, quar, mom_hash, peer, now)
    )
  )

def L.nobody_answers_for_a_relayed_momentum(f, rej, quar, mom_hash, peer, now, ttl, t):
  +after = M.Guard.apply_add(M.Failure.poisons(f), rej, mom_hash, now, ttl)
  (bool_and_intro(
    L.bool_eq(M.TtlSet.has(quar, peer, t), M.TtlSet.has(quar, peer, t)),
    L.bool_eq(M.TtlSet.has(after, mom_hash, t), M.TtlSet.has(after, mom_hash, t)),
    bool_eq_refl(M.TtlSet.has(quar, peer, t)),
    bool_eq_refl(M.TtlSet.has(after, mom_hash, t))
  ), {==})

def lt_max(+local: Nat, +a: Nat, +b: Nat) -> {Nat.is_lt(local, M.PeerHead.max(a, b)) == Bool.or(Nat.is_lt(local, a), Nat.is_lt(local, b)) : Bool}:
  match local a b:
    case 0n 0n 0n:
      {==}
    case 0n 0n 1n+_:
      {==}
    case 0n 1n+_ 0n:
      {==}
    case 0n 1n+_ 1n+_:
      {==}
    case 1n+_ 0n 0n:
      {==}
    case 1n+_ 0n 1n+_:
      {==}
    case 1n+l 1n+x 0n:
      Equal.sym(Bool, Bool.or(Nat.is_lt(l, x), False{}), Nat.is_lt(l, x), bool_or_false_r(Nat.is_lt(l, x)))
    case 1n+l 1n+x 1n+y:
      lt_max(l, x, y)

def lags_after(+higher: Bool, +held: Nat, +relayed: Nat, +unimported: Bool, +parent: Nat, +local: Nat) -> {L.bool_eq(M.PeerHead.lags(M.PeerHead.pass_on.go(higher, held, relayed, unimported, parent), local), Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent))) == True{} : Bool}:
  match higher:
    case True{}:
      %Equal.sym(Bool, Nat.is_lt(local, M.PeerHead.max(held, parent)), Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent)), lt_max(local, held, parent)) : {L.bool_eq(_, Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent))) == True{} : Bool}
      bool_eq_refl(Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent)))
    case False{}:
      %Equal.sym(Bool, Nat.is_lt(local, M.PeerHead.max(held, parent)), Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent)), lt_max(local, held, parent)) : {L.bool_eq(_, Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent))) == True{} : Bool}
      bool_eq_refl(Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent)))

def goal_checked(+behind: Bool, +next: Bool, +held: Nat, +relayed: Nat, +local: Nat, e: {Nat.is_lt(local, held) == behind : Bool}) -> {L.bool_eq(Nat.is_lt(local, M.PeerHead.goal.go(behind, next, held, relayed)), Bool.or(behind, Bool.and(next, Nat.is_lt(local, relayed)))) == True{} : Bool}:
  match behind next:
    case True{} True{}:
      %Equal.sym(Bool, Nat.is_lt(local, held), True{}, e) : {L.bool_eq(_, True{}) == True{} : Bool}
      {==}
    case True{} False{}:
      %Equal.sym(Bool, Nat.is_lt(local, held), True{}, e) : {L.bool_eq(_, True{}) == True{} : Bool}
      {==}
    case False{} True{}:
      bool_eq_refl(Nat.is_lt(local, relayed))
    case False{} False{}:
      %Equal.sym(Bool, Nat.is_lt(local, held), False{}, e) : {L.bool_eq(_, False{}) == True{} : Bool}
      {==}

def L.relayed_momentum_advertises_its_parent_only(p, parent, local):
  match p:
    case M.PeerHead{held, relayed, unimported}:
      lags_after(Nat.is_lt(relayed, 1n+parent), held, relayed, unimported, parent, local)

def goal_is_held(+behind: Bool, +held: Nat, +relayed: Nat) -> {held == M.PeerHead.goal.go(behind, False{}, held, relayed) : Nat}:
  match behind:
    case True{}:
      {==}
    case False{}:
      {==}

def new_checked(+higher: Bool, +held: Nat, +relayed: Nat, +unimported: Bool, +parent: Nat, +local: Nat) -> {Bool.or(Bool.not(higher), L.bool_eq(L.has_goal(M.PeerHead.pass_on.go(higher, held, relayed, unimported, parent), local), Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent)))) == True{} : Bool}:
  match higher:
    case True{}:
      %goal_is_held(Nat.is_lt(local, M.PeerHead.max(held, parent)), M.PeerHead.max(held, parent), 1n+parent) : {L.bool_eq(Nat.is_lt(local, _), Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent))) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_lt(local, M.PeerHead.max(held, parent)), Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent)), lt_max(local, held, parent)) : {L.bool_eq(_, Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent))) == True{} : Bool}
      bool_eq_refl(Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent)))
    case False{}:
      {==}

def left_out_checked(+same: Bool, +held: Nat, +relayed: Nat, +unimported: Bool, +local: Nat) -> {L.bool_eq(L.has_goal(M.PeerHead.leave_out.go(same, held, relayed, unimported), local), Bool.or(Nat.is_lt(local, held), Bool.and(Bool.and(Bool.or(unimported, same), Nat.is_eq(relayed, 1n+held)), Nat.is_lt(local, relayed)))) == True{} : Bool}:
  match same unimported:
    case True{} True{}:
      goal_checked(Nat.is_lt(local, held), Nat.is_eq(relayed, 1n+held), held, relayed, local, {==})
    case True{} False{}:
      goal_checked(Nat.is_lt(local, held), Nat.is_eq(relayed, 1n+held), held, relayed, local, {==})
    case False{} True{}:
      goal_checked(Nat.is_lt(local, held), Nat.is_eq(relayed, 1n+held), held, relayed, local, {==})
    case False{} False{}:
      goal_checked(Nat.is_lt(local, held), False{}, held, relayed, local, {==})

def L.relayed_momentum_is_sought_only_if_left_out(p, parent, height, local):
  match p:
    case M.PeerHead{held, relayed, unimported}:
      bool_and_intro(
        L.check_new(M.PeerHead{held, relayed, unimported}, parent, local),
        L.check_left_out(M.PeerHead{held, relayed, unimported}, height, local),
        new_checked(Nat.is_lt(relayed, 1n+parent), held, relayed, unimported, parent, local),
        left_out_checked(Nat.is_eq(relayed, height), held, relayed, unimported, local)
      )
