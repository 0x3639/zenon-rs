import Base
import ./sync_reorg.bend as M
import ./LAWS.bend as L

# Machine-checked proofs of all 19 laws in test/bend/sync_reorg/LAWS.bend.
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

def stage4b_post_prod_case(+idx: Nat, +ab_ok: Bool, +mom_ok: Bool, +clen: Nat) -> {L.outcome_eq(M.Stage4b.drain_jobs.step(M.Stage4b.check_ch(clen, ab_ok, mom_ok), idx, M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}}), M.Stage4.serial_go.step(M.Stage4b.check_ch(clen, ab_ok, mom_ok), idx, M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})) == True{} : Bool}:
  match ab_ok mom_ok clen:
    case False{} _ _:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
    case True{} False{} 0n:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})
    case True{} False{} 1n+_:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispUncommittedBody{}})
    case True{} True{} _:
      outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})

def stage4b_post_prod_full(+idx: Nat, +clen: Nat, +rest_out: M.BatchOutcome) -> {L.outcome_eq(M.Stage4b.drain_jobs.step(M.Stage4b.classify_mom_ch(clen), idx, M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}}), M.Stage4.serial_go.step(M.Stage4b.classify_mom_ch(clen), idx, rest_out)) == True{} : Bool}:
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
        case M.PreStaticInvalid{}:
          outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})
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
              outcome_eq_refl(M.BatchOutcome{idx, idx, True{}, idx, M.DispPoisoning{}})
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

def reserve_miss_short_case(+tokens: Nat, +rate: Nat) -> {L.check_reserve_miss.short(rate, M.Budget.reserve.short(rate, tokens, 8n), tokens) == True{} : Bool}:
  match rate:
    case 0n:
      nat_eq_refl(tokens)
    case 1n+_:
      nat_eq_refl(Nat.sub(8n, tokens))

def reserve_miss_in_burst_case(+tokens: Nat, +rate: Nat, +ge: Bool, hge: {Nat.is_ge(tokens, 8n) == ge : Bool}) -> {L.check_reserve_miss.in_burst(Nat.is_ge(tokens, 8n), rate, M.Budget.reserve.in_burst(ge, rate, tokens, 8n), tokens) == True{} : Bool}:
  match ge:
    case True{}:
      %Equal.sym(Bool, Nat.is_ge(tokens, 8n), True{}, hge) : {L.check_reserve_miss.in_burst(_, rate, M.ResImmediate{Nat.sub(tokens, 8n)}, tokens) == True{} : Bool}
      nat_eq_refl(Nat.sub(tokens, 8n))
    case False{}:
      %Equal.sym(Bool, Nat.is_ge(tokens, 8n), False{}, hge) : {L.check_reserve_miss.in_burst(_, rate, M.Budget.reserve.short(rate, tokens, 8n), tokens) == True{} : Bool}
      reserve_miss_short_case(tokens, rate)

def reserve_miss_case(+tokens: Nat, +rate: Nat, +cap: Nat, +over: Bool, hover: {Nat.is_gt(8n, cap) == over : Bool}) -> {L.check_reserve_miss(tokens, rate, cap, M.Budget.reserve.go(over, rate, tokens, 8n)) == True{} : Bool}:
  match over:
    case True{}:
      %Equal.sym(Bool, Nat.is_gt(8n, cap), True{}, hover) : {L.check_reserve_miss.go(_, rate, M.ResRefused{tokens}, tokens) == True{} : Bool}
      nat_eq_refl(tokens)
    case False{}:
      %Equal.sym(Bool, Nat.is_gt(8n, cap), False{}, hover) : {L.check_reserve_miss.go(_, rate, M.Budget.reserve.in_burst(Nat.is_ge(tokens, 8n), rate, tokens, 8n), tokens) == True{} : Bool}
      reserve_miss_in_burst_case(tokens, rate, Nat.is_ge(tokens, 8n), {==})

def L.request_budget_miss_costs_8x_hit_and_paces_deficit(tokens, rate, cap):
  reserve_miss_case(tokens, rate, cap, Nat.is_gt(8n, cap), {==})

def L.request_budget_refill_clamped_to_burst_cap(tokens, elapsed, rate, cap):
  nat_min_le_right_go(Nat.add(tokens, Nat.mul(elapsed, rate)), cap, Nat.is_le(Nat.add(tokens, Nat.mul(elapsed, rate)), cap), {==})
