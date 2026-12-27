import Base

# A formal model of Zenon v2's AccountPool and AcknowledgementRequirement
# matching go-zenon@175f3056 (chain/account_pool.go & chain/acknowledgement_recency.go):
#   - AccountPool same-height < hash replacement & spend-once conservation
#   - Priority comparison of incoming batch head (highest height) vs competitor at prev_h + 1
#   - Atomic ContractReceive + descendant batch insert, pop, rebase & force_add keep-later
#   - AcknowledgementRequirement: height-1 rule, embedded exemption, canonical hash check,
#     and per-spork cache-active freshness (including delayed activation; NO max_age bound)
#   - uncommitted_count == 0 IBD fast-path equivalence & read-only StableAccountView
#
#   crate / subsystem                                model
#   -----------------                                -----
#   AccountPool::higher_priority (< hash tie)        Pool.higher_priority
#   AccountManager atomic batch insert/keep/pop      AcctPool.{insert,pop,rebase}
#   AcknowledgementRequirement spork-set & Filter    AckReq.{is_active,check,filter}
#   AccountPool IBD fast-path & StableAccountView    PoolSystem.{commit_momentum_fast,slow,read_account}

# =============================================================================
# 1. AccountPool: Same-Height < Hash Replacement, Spend-Once & Atomic Batches
# =============================================================================

# A single account block inside an atomic PoolBatch.
# `sig_tag` models non-hashed stored bytes that EqualBytes compares while
# Identifier() compares only (height, hash): the signature of a user's block, or
# the ChangesHash of an embedded contract's block, which nobody signs. An odd
# number is a signature and an even one a ChangesHash, with 0n for the zero hash
# (see SigTag.is_changes_hash). So a batch says itself whether it is a contract's.
#
# Three things of go-zenon-v1 have no place in this model; the unit tests of the
# pool have them (account_pool_liveness_tests.rs):
#   - Every batch of a contract counts as a contract receive. go-zenon-v1 corrects
#     the plasma of a block only if it is one (account_pool.go:1587).
#   - A block has no previous hash, so there is no repeat with another one at the
#     same height. go-zenon-v1 answers ErrAccountBlockGap, forced or not.
#   - A user's block has no ChangesHash. In go-zenon-v1 it may have one, and the
#     price replaces it all the same (1605).
type PoolBlock is Data:
  PoolBlock{
    height: Nat,
    hash: Nat,
    total_plasma: Nat,
    base_plasma: Nat,
    spend: Nat,
    batch_id: Nat,
    ack_h: Nat,
    sig_tag: Nat
  }

# An atomic insertion unit: a user send (1 block) or a ContractReceive with its
# descendants stored in ascending height order [prev_h+1 .. end_h], so:
#   - Batch.first(b) is the block at prev_h + 1 (competitor height in Go),
#   - Batch.head(b)  is the highest-height block (the ContractReceive head).
# Stored in AcctPool.batches as a stack (newest / highest batch at head).
type PoolBatch is Data:
  PoolBatch{
    batch_id: Nat,
    prev_h: Nat,
    blocks: +List<PoolBlock>
  }

# Per-account pool state layered over confirmed (stable_h, stable_bal).
type AcctPool is Data:
  AcctPool{
    stable_h: Nat,
    stable_bal: Nat,
    batches: +List<PoolBatch>
  }

type PoolAction is Data:
  PAInsert{batch: PoolBatch, force: Bool}
  PAPop{}
  PARebase{new_stable_h: Nat, new_stable_bal: Nat, mom_frontier_h: Nat}

type PoolStepOut is Data:
  PoolOk{pool: AcctPool}
  PoolRefused{pool: AcctPool}

def PoolStepOut.pool(+o: PoolStepOut) -> AcctPool:
  match o:
    case PoolOk{p}:
      p
    case PoolRefused{p}:
      p

def PoolStepOut.is_ok(+o: PoolStepOut) -> Bool:
  match o:
    case PoolOk{_}:
      True{}
    case PoolRefused{_}:
      False{}

def AcctPool.init(+stable_h: Nat, +stable_bal: Nat) -> AcctPool:
  AcctPool{stable_h, stable_bal, Nil{}}

def AcctPool.stable_h_of(+ap: AcctPool) -> Nat:
  match ap:
    case AcctPool{sh, sb, bs}:
      sh

def AcctPool.stable_bal_of(+ap: AcctPool) -> Nat:
  match ap:
    case AcctPool{sh, sb, bs}:
      sb

def AcctPool.batches_of(+ap: AcctPool) -> +List<PoolBatch>:
  match ap:
    case AcctPool{sh, sb, bs}:
      bs

# Priority comparator for AccountPool same-height replacement:
#   a beats b iff a.total_plasma * b.base_plasma > b.total_plasma * a.base_plasma
#   OR (equal ratio AND a.hash < b.hash).
# Strictly smaller hash wins on exact tie (opposite of ContentSelector's >).
def Pool.higher_priority.cmp(+c: Cmp, +a_hash: Nat, +b_hash: Nat) -> Bool:
  match c:
    case GT{}:
      True{}
    case LT{}:
      False{}
    case EQ{}:
      Nat.is_lt(a_hash, b_hash)

def Pool.higher_priority(+a: PoolBlock, +b: PoolBlock) -> Bool:
  match a b:
    case PoolBlock{_, ah, atp, abp, _, _, _, _} PoolBlock{_, bh, btp, bbp, _, _, _, _}:
      Pool.higher_priority.cmp(Nat.cmp(Nat.mul(atp, bbp), Nat.mul(btp, abp)), ah, bh)

# Wire-byte equality matching Go AccountBlock.EqualBytes(): compares all stored
# fields (including non-hashed sig_tag) while excluding internal pool batch_id.
def PoolBlock.equal_bytes(+a: PoolBlock, +b: PoolBlock) -> Bool:
  match a b:
    case PoolBlock{h1, hs1, tp1, bp1, sp1, _, ack1, st1} PoolBlock{h2, hs2, tp2, bp2, sp2, _, ack2, st2}:
      Bool.and(Nat.is_eq(h1, h2),
        Bool.and(Nat.is_eq(hs1, hs2),
          Bool.and(Nat.is_eq(tp1, tp2),
            Bool.and(Nat.is_eq(bp1, bp2),
              Bool.and(Nat.is_eq(sp1, sp2),
                Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2)))))))

def Blocks.equal_bytes(+xs: +List<PoolBlock>, +ys: +List<PoolBlock>) -> Bool:
  match xs ys:
    case Nil{} Nil{}:
      True{}
    case Con{x, tx} Con{y, ty}:
      Bool.and(PoolBlock.equal_bytes(x, y), Blocks.equal_bytes(tx, ty))
    case _ _:
      False{}

def Blocks.len(+bs: +List<PoolBlock>) -> Nat:
  match bs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Blocks.len(t)

def Blocks.spend(+bs: +List<PoolBlock>) -> Nat:
  match bs:
    case Nil{}:
      0n
    case Con{PoolBlock{_, _, _, _, sp, _, _, _}, t}:
      Nat.add(sp, Blocks.spend(t))

def Blocks.all_batch_id(+bs: +List<PoolBlock>, +bid: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{PoolBlock{_, _, _, _, _, b_bid, _, _}, t}:
      Bool.and(Nat.is_eq(b_bid, bid), Blocks.all_batch_id(t, bid))

def Blocks.has_batch_id(+bs: +List<PoolBlock>, +bid: Nat) -> Bool:
  match bs:
    case Nil{}:
      False{}
    case Con{PoolBlock{_, _, _, _, _, b_bid, _, _}, t}:
      Bool.or(Nat.is_eq(b_bid, bid), Blocks.has_batch_id(t, bid))

def Blocks.heights_contig(+bs: +List<PoolBlock>, +start_h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{PoolBlock{h, _, _, _, _, _, _, _}, t}:
      Bool.and(Nat.is_eq(h, start_h), Blocks.heights_contig(t, 1n+start_h))

def Blocks.all_ack_le(+bs: +List<PoolBlock>, +max_h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{PoolBlock{_, _, _, _, _, _, ah, _}, t}:
      Bool.and(Nat.is_le(ah, max_h), Blocks.all_ack_le(t, max_h))

def Blocks.last(+bs: +List<PoolBlock>) -> Maybe<&2, PoolBlock>:
  match bs:
    case Nil{}:
      None{}
    case Con{h, Nil{}}:
      Some{h}
    case Con{_, Con{h2, t}}:
      Blocks.last(Con{h2, t})

def Blocks.drop_last(+bs: +List<PoolBlock>) -> +List<PoolBlock>:
  match bs:
    case Nil{}:
      Nil{}
    case Con{_, Nil{}}:
      Nil{}
    case Con{h, Con{h2, t}}:
      Con{h, Blocks.drop_last(Con{h2, t})}

# Result of searching all pending batches for a block at height `h`:
#   - HHead{batch, blk}: matched the head (last) block of `batch`
#   - HDesc{blk}:        matched a non-head descendant inside a multi-block batch
#   - HMiss{}:           no pending block at height `h`
type HeightMatch is Data:
  HMiss{}
  HHead{batch: PoolBatch, blk: PoolBlock}
  HDesc{blk: PoolBlock}

def Blocks.find_match_by_height(+blks: +List<PoolBlock>, +h: Nat, +owner: PoolBatch) -> HeightMatch:
  match blks:
    case Nil{}:
      HMiss{}
    case Con{PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}, Nil{}}:
      Bool.pick(HeightMatch, Nat.is_eq(bh, h), HHead{owner, PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}}, HMiss{})
    case Con{PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}, Con{b2, t}}:
      Bool.pick(HeightMatch, Nat.is_eq(bh, h), HDesc{PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}}, Blocks.find_match_by_height(Con{b2, t}, h, owner))

def HeightMatch.or_else(+a: HeightMatch, +b: HeightMatch) -> HeightMatch:
  match a:
    case HMiss{}:
      b
    case HHead{owner, blk}:
      HHead{owner, blk}
    case HDesc{blk}:
      HDesc{blk}

def HeightMatch.block_of(+hm: HeightMatch) -> Maybe<&2, PoolBlock>:
  match hm:
    case HMiss{}:
      None{}
    case HHead{_, blk}:
      Some{blk}
    case HDesc{blk}:
      Some{blk}

def Batch.id_of(+b: PoolBatch) -> Nat:
  match b:
    case PoolBatch{bid, _, _}:
      bid

def Batch.prev_h(+b: PoolBatch) -> Nat:
  match b:
    case PoolBatch{_, ph, _}:
      ph

def Batch.blocks_of(+b: PoolBatch) -> +List<PoolBlock>:
  match b:
    case PoolBatch{_, _, blks}:
      blks

def Batch.len(+b: PoolBatch) -> Nat:
  Blocks.len(Batch.blocks_of(b))

def Batch.end_h(+b: PoolBatch) -> Nat:
  match b:
    case PoolBatch{_, ph, blks}:
      Nat.add(ph, Blocks.len(blks))

def Batch.spend(+b: PoolBatch) -> Nat:
  Blocks.spend(Batch.blocks_of(b))

# First block of batch (at height prev_h + 1): competitor block in Go.
def Batch.first(+b: PoolBatch) -> Maybe<&2, PoolBlock>:
  match b:
    case PoolBatch{_, _, Nil{}}:
      None{}
    case PoolBatch{_, _, Con{r, _}}:
      Some{r}

# Head block of batch (highest height = end_h): ContractReceive head in Go.
def Batch.head(+b: PoolBatch) -> Maybe<&2, PoolBlock>:
  Blocks.last(Batch.blocks_of(b))

def PoolBlock.hash_of_opt(+m: Maybe<&2, PoolBlock>) -> Nat:
  match m:
    case None{}:
      0n
    case Some{PoolBlock{_, hs, _, _, _, _, _, _}}:
      hs

def Batch.head_hash(+b: PoolBatch) -> Nat:
  PoolBlock.hash_of_opt(Batch.head(b))

def Batch.same_id(+a: PoolBatch, +b: PoolBatch) -> Bool:
  Bool.and(Nat.is_eq(Batch.end_h(a), Batch.end_h(b)), Nat.is_eq(Batch.head_hash(a), Batch.head_hash(b)))

def Batch.same_bytes(+a: PoolBatch, +b: PoolBatch) -> Bool:
  Bool.and(Batch.same_id(a, b), Blocks.equal_bytes(Batch.blocks_of(a), Batch.blocks_of(b)))

def Batch.well_formed(+b: PoolBatch) -> Bool:
  match b:
    case PoolBatch{bid, ph, blks}:
      Bool.and(Nat.is_gt(Blocks.len(blks), 0n), Bool.and(Blocks.all_batch_id(blks, bid), Blocks.heights_contig(blks, 1n+ph)))

def Batch.all_ack_le(+b: PoolBatch, +max_h: Nat) -> Bool:
  Blocks.all_ack_le(Batch.blocks_of(b), max_h)

# Whether a block with this `sig_tag` belongs to an embedded contract.
def SigTag.is_changes_hash(+tag: Nat) -> Bool:
  match tag:
    case 0n:
      True{}
    case 1n+t:
      Bool.not(SigTag.is_changes_hash(t))

def PoolBlock.is_immutable(+m: Maybe<&2, PoolBlock>) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{PoolBlock{_, _, _, _, _, _, _, tag}}:
      Bool.and(SigTag.is_changes_hash(tag), Nat.is_gt(tag, 0n))

# Whether no price replaces batch `b`: it is an embedded contract's and has a
# ChangesHash (go-zenon-v1 account_pool.go:1605-1608, ErrEmbeddedBlockImmutable).
def Batch.is_immutable(+b: PoolBatch) -> Bool:
  PoolBlock.is_immutable(Batch.head(b))

# What a block's hash covers is the same: height, hash, spend and acknowledgement.
def PoolBlock.same_hashed(+a: PoolBlock, +b: PoolBlock) -> Bool:
  match a b:
    case PoolBlock{h1, hs1, _, _, sp1, _, ack1, _} PoolBlock{h2, hs2, _, _, sp2, _, ack2, _}:
      Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(sp1, sp2), Nat.is_eq(ack1, ack2))))

def Blocks.same_hashed(+xs: +List<PoolBlock>, +ys: +List<PoolBlock>) -> Bool:
  match xs ys:
    case Nil{} Nil{}:
      True{}
    case Con{x, tx} Con{y, ty}:
      Bool.and(PoolBlock.same_hashed(x, y), Blocks.same_hashed(tx, ty))
    case _ _:
      False{}

# `cand` has no plasma, `pending` has some, and both have the same ChangesHash.
def PoolBlock.clears_plasma(+cand: Maybe<&2, PoolBlock>, +pending: Maybe<&2, PoolBlock>) -> Bool:
  match cand pending:
    case Some{PoolBlock{_, _, tp1, bp1, _, _, _, tag1}} Some{PoolBlock{_, _, tp2, bp2, _, _, _, tag2}}:
      +same_changes = Bool.and(SigTag.is_changes_hash(tag2), Nat.is_eq(tag1, tag2))
      +forged = Bool.or(Nat.is_gt(tp2, 0n), Nat.is_gt(bp2, 0n))
      +cleared = Bool.and(Nat.is_eq(tp1, 0n), Nat.is_eq(bp1, 0n))
      Bool.and(same_changes, Bool.and(forged, cleared))
    case _ _:
      False{}

# Whether `cand` is the pending contract receive `pending` without its plasma
# fields (go-zenon-v1 account_pool.go:1586-1600). Those have to be zero, but the
# hash does not cover them, so a peer can send a copy with others. In Go the same
# hash means the same hashed fields; in the model that is a condition of its own.
def Batch.corrects_plasma(+cand: PoolBatch, +pending: PoolBatch) -> Bool:
  +same = Bool.and(Batch.same_id(cand, pending), Blocks.same_hashed(Batch.blocks_of(cand), Batch.blocks_of(pending)))
  Bool.and(same, PoolBlock.clears_plasma(Batch.head(cand), Batch.head(pending)))

def Batches.len(+bs: +List<PoolBatch>) -> Nat:
  match bs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Batches.len(t)

def Batches.frontier_h(+bs: +List<PoolBatch>, +stable_h: Nat) -> Nat:
  match bs:
    case Nil{}:
      stable_h
    case Con{top, _}:
      Batch.end_h(top)

def Batches.spend(+bs: +List<PoolBatch>) -> Nat:
  match bs:
    case Nil{}:
      0n
    case Con{b, t}:
      Nat.add(Batch.spend(b), Batches.spend(t))

def Batches.block_count(+bs: +List<PoolBatch>) -> Nat:
  match bs:
    case Nil{}:
      0n
    case Con{b, t}:
      Nat.add(Batch.len(b), Batches.block_count(t))

def Batches.has_batch_id(+bs: +List<PoolBatch>, +bid: Nat) -> Bool:
  match bs:
    case Nil{}:
      False{}
    case Con{b, t}:
      Bool.or(Blocks.has_batch_id(Batch.blocks_of(b), bid), Batches.has_batch_id(t, bid))

def Batches.all_ack_le(+bs: +List<PoolBatch>, +max_h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{b, t}:
      Bool.and(Batch.all_ack_le(b, max_h), Batches.all_ack_le(t, max_h))

def Batches.all_end_le(+bs: +List<PoolBatch>, +h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{b, t}:
      Bool.and(Nat.is_le(Batch.end_h(b), h), Batches.all_end_le(t, h))

def Batches.well_formed(+bs: +List<PoolBatch>, +stable_h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{b, t}:
      Bool.and(Batch.well_formed(b), Bool.and(Nat.is_eq(Batch.prev_h(b), Batches.frontier_h(t, stable_h)), Batches.well_formed(t, stable_h)))

def Batches.rev(+bs: +List<PoolBatch>, +acc: +List<PoolBatch>) -> +List<PoolBatch>:
  match bs:
    case Nil{}:
      acc
    case Con{b, t}:
      Batches.rev(t, Con{b, acc})

def Batches.append(+xs: +List<PoolBatch>, +ys: +List<PoolBatch>) -> +List<PoolBatch>:
  match xs:
    case Nil{}:
      ys
    case Con{b, t}:
      Con{b, Batches.append(t, ys)}

# Lookup any pending block at height `h` across ALL batches (distinguishing batch
# head vs bare descendant), matching Go frontier.ByHeight(identifier.Height) and
# AccountBlock.EqualBytes() (which includes DescendantBlocks on batch heads).
def Batches.find_match_by_height(+bs: +List<PoolBatch>, +h: Nat) -> HeightMatch:
  match bs:
    case Nil{}:
      HMiss{}
    case Con{b, t}:
      HeightMatch.or_else(Blocks.find_match_by_height(Batch.blocks_of(b), h, b), Batches.find_match_by_height(t, h))

def Batches.find_by_height(+bs: +List<PoolBatch>, +h: Nat) -> Maybe<&2, PoolBlock>:
  HeightMatch.block_of(Batches.find_match_by_height(bs, h))

def PoolBlock.same_id_blocks(+a: PoolBlock, +b: PoolBlock) -> Bool:
  match a b:
    case PoolBlock{h1, hs1, _, _, _, _, _, _} PoolBlock{h2, hs2, _, _, _, _, _, _}:
      Bool.and(Nat.is_eq(h1, h2), Nat.is_eq(hs1, hs2))

def AcctPool.match_is_dup_noop.head(+cand: PoolBatch, +cand_head: PoolBlock, +existing_batch: PoolBatch, +existing_head: PoolBlock, +force: Bool) -> Bool:
  +same_id = PoolBlock.same_id_blocks(cand_head, existing_head)
  +same_rec = Blocks.equal_bytes(Batch.blocks_of(existing_batch), Batch.blocks_of(cand))
  Bool.and(same_id, Bool.or(Bool.not(force), same_rec))

def AcctPool.match_is_dup_noop.desc(+cand: PoolBatch, +cand_head: PoolBlock, +existing_blk: PoolBlock, +force: Bool) -> Bool:
  +same_id = PoolBlock.same_id_blocks(cand_head, existing_blk)
  +single_eq = Bool.and(Nat.is_eq(Batch.len(cand), 1n), PoolBlock.equal_bytes(existing_blk, cand_head))
  Bool.and(same_id, Bool.or(Bool.not(force), single_eq))

def AcctPool.match_is_dup_noop(+cand: PoolBatch, +cand_head: Maybe<&2, PoolBlock>, +hm: HeightMatch, +force: Bool) -> Bool:
  match cand_head hm:
    case Some{ch} HHead{eb, eh}:
      AcctPool.match_is_dup_noop.head(cand, ch, eb, eh, force)
    case Some{ch} HDesc{eblk}:
      AcctPool.match_is_dup_noop.desc(cand, ch, eblk, force)
    case _ _:
      False{}

# Whether `cand` repeats a pending block, forced only if all bytes are the same.
def AcctPool.is_pending_dup_noop(+bs: +List<PoolBatch>, +cand: PoolBatch, +force: Bool) -> Bool:
  AcctPool.match_is_dup_noop(cand, Batch.head(cand), Batches.find_match_by_height(bs, Batch.end_h(cand)), force)

def AcctPool.frontier_h(+ap: AcctPool) -> Nat:
  match ap:
    case AcctPool{sh, _, bs}:
      Batches.frontier_h(bs, sh)

def AcctPool.pending_spend(+ap: AcctPool) -> Nat:
  Batches.spend(AcctPool.batches_of(ap))

def AcctPool.avail_bal(+ap: AcctPool) -> Nat:
  match ap:
    case AcctPool{_, sb, bs}:
      Nat.sub(sb, Batches.spend(bs))

def AcctPool.block_count(+ap: AcctPool) -> Nat:
  Batches.block_count(AcctPool.batches_of(ap))

def AcctPool.well_formed(+ap: AcctPool) -> Bool:
  match ap:
    case AcctPool{sh, _, bs}:
      Batches.well_formed(bs, sh)

# Split stack `bs` around the competitor batch at `prev_h == target_h`:
# returns SplitFound{above, comp, kept} where bs == append(above, Con{comp, kept}).
type SplitRes is Data:
  SplitMiss{}
  SplitFound{above: +List<PoolBatch>, comp: PoolBatch, kept: +List<PoolBatch>}

def Batches.split_cons(+b: PoolBatch, +r: SplitRes) -> SplitRes:
  match r:
    case SplitMiss{}:
      SplitMiss{}
    case SplitFound{above, comp, kept}:
      SplitFound{Con{b, above}, comp, kept}

def Batches.split_at(+bs: +List<PoolBatch>, +target_h: Nat) -> SplitRes:
  match bs:
    case Nil{}:
      SplitMiss{}
    case Con{b, t}:
      Bool.pick(SplitRes, Nat.is_eq(Batch.prev_h(b), target_h), SplitFound{Nil{}, b, t}, Batches.split_cons(b, Batches.split_at(t, target_h)))

# N35: Go compares the incoming batch's HEAD block (highest height, e.g. ContractReceive)
# against the existing competitor block at previous.height + 1 (Batch.first).
def Pool.priority_ok.roots(+a: Maybe<&2, PoolBlock>, +b: Maybe<&2, PoolBlock>) -> Bool:
  match a b:
    case Some{ra} Some{rb}:
      Pool.higher_priority(ra, rb)
    case _ _:
      False{}

def Pool.priority_ok(+cand: PoolBatch, +comp: PoolBatch, +force: Bool) -> Bool:
  match force:
    case True{}:
      True{}
    case False{}:
      Pool.priority_ok.roots(Batch.head(cand), Batch.first(comp))

def AcctPool.try_push(+orig: AcctPool, +sh: Nat, +sb: Nat, +kept: +List<PoolBatch>, +b: PoolBatch) -> PoolStepOut:
  +new_spend = Nat.add(Batch.spend(b), Batches.spend(kept))
  +fits = Nat.is_le(new_spend, sb)
  Bool.pick(PoolStepOut, fits, PoolOk{AcctPool{sh, sb, Con{b, kept}}}, PoolRefused{orig})

# B3: Re-adds compatible later pending batches bottom-up after a forced
# same-identifier byte-different replacement (go-zenon account_pool.go:460-469).
def Batches.readd_kept(+asc: +List<PoolBatch>, +sh: Nat, +sb: Nat, +cur_bs: +List<PoolBatch>) -> +List<PoolBatch>:
  match asc:
    case Nil{}:
      cur_bs
    case Con{later, t}:
      +wf_l = Batch.well_formed(later)
      +contig = Nat.is_eq(Batch.prev_h(later), Batches.frontier_h(cur_bs, sh))
      +fits = Nat.is_le(Nat.add(Batch.spend(later), Batches.spend(cur_bs)), sb)
      +ok = Bool.and(wf_l, Bool.and(contig, fits))
      Bool.pick(+List<PoolBatch>, ok, Batches.readd_kept(t, sh, sb, Con{later, cur_bs}), cur_bs)

def AcctPool.try_replace_keep(+orig: AcctPool, +sh: Nat, +sb: Nat, +above: +List<PoolBatch>, +kept: +List<PoolBatch>, +b: PoolBatch) -> PoolStepOut:
  +new_spend = Nat.add(Batch.spend(b), Batches.spend(kept))
  +fits = Nat.is_le(new_spend, sb)
  +readded = Batches.readd_kept(Batches.rev(above, Nil{}), sh, sb, Con{b, kept})
  Bool.pick(PoolStepOut, fits, PoolOk{AcctPool{sh, sb, readded}}, PoolRefused{orig})

# A repeat of what is pending already. A forced one changes nothing
# (go-zenon-v1 account_pool.go:1768-1773). Any other one is refused
# (1603, ErrBlockAlreadyInPool), unless it corrects the plasma of the contract
# receive on the same previous block: it takes its place then, and all that is
# pending above stays (1586-1600).
def AcctPool.insert_repeat(+orig: AcctPool, +sh: Nat, +sb: Nat, +b: PoolBatch, +force: Bool, +sp: SplitRes) -> PoolStepOut:
  match force sp:
    case True{} _:
      PoolOk{orig}
    case False{} SplitMiss{}:
      PoolRefused{orig}
    case False{} SplitFound{above, comp, kept}:
      +corrects = Batch.corrects_plasma(b, comp)
      Bool.pick(PoolStepOut, corrects, PoolOk{AcctPool{sh, sb, Batches.append(above, Con{b, kept})}}, PoolRefused{orig})

# B3 + Go account_pool.go replacement, repeats & keep-later:
#   - First: check Batches.find_by_height(bs, Batch.end_h(b)) across ALL pending blocks
#     (including descendants inside multi-block batches);
#     if same_id && (!force || same_bytes) -> a repeat, see AcctPool.insert_repeat
#   - Otherwise split at strict batch boundary `prev_h` (SplitMiss -> PoolRefused,
#     ErrAccountBlockGap):
#     - same_id && (!force || same_bytes) -> a repeat again
#     - same_id && force && !same_bytes   -> replace `comp`, re-add `above` bottom-up
#     - !same_id                          -> refuse if `comp` is immutable and !force, else
#                                            check priority, drop `above`, push `b` onto `kept`
def AcctPool.insert_replace.split(+orig: AcctPool, +sh: Nat, +sb: Nat, +bs: +List<PoolBatch>, +b: PoolBatch, +force: Bool, +sp: SplitRes) -> PoolStepOut:
  match sp:
    case SplitMiss{}:
      PoolRefused{orig}
    case SplitFound{above, comp, kept}:
      +is_same_id = Batch.same_id(b, comp)
      +noop = Bool.or(Bool.not(force), Batch.same_bytes(b, comp))
      +replaceable = Bool.or(force, Bool.not(Batch.is_immutable(comp)))
      +prio = Bool.and(replaceable, Pool.priority_ok(b, comp, force))
      Bool.pick(PoolStepOut, is_same_id,
        Bool.pick(PoolStepOut, noop, AcctPool.insert_repeat(orig, sh, sb, b, force, SplitFound{above, comp, kept}), AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)),
        Bool.pick(PoolStepOut, prio, AcctPool.try_push(orig, sh, sb, kept, b), PoolRefused{orig}))

def AcctPool.insert_replace(+orig: AcctPool, +sh: Nat, +sb: Nat, +bs: +List<PoolBatch>, +b: PoolBatch, +force: Bool, +sp: SplitRes) -> PoolStepOut:
  Bool.pick(PoolStepOut, AcctPool.is_pending_dup_noop(bs, b, force),
    AcctPool.insert_repeat(orig, sh, sb, b, force, sp),
    AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp))

def AcctPool.insert_valid(+ap: AcctPool, +sh: Nat, +sb: Nat, +bs: +List<PoolBatch>, +b: PoolBatch, +force: Bool) -> PoolStepOut:
  +fh = Batches.frontier_h(bs, sh)
  +ph = Batch.prev_h(b)
  +too_old = Nat.is_lt(ph, sh)
  +is_ff = Nat.is_eq(ph, fh)
  Bool.pick(PoolStepOut, too_old, PoolRefused{ap}, Bool.pick(PoolStepOut, is_ff, AcctPool.try_push(ap, sh, sb, bs, b), AcctPool.insert_replace(ap, sh, sb, bs, b, force, Batches.split_at(bs, ph))))

def AcctPool.insert(+ap: AcctPool, +b: PoolBatch, +force: Bool) -> PoolStepOut:
  match ap:
    case AcctPool{sh, sb, bs}:
      Bool.pick(PoolStepOut, Batch.well_formed(b), AcctPool.insert_valid(AcctPool{sh, sb, bs}, sh, sb, bs, b, force), PoolRefused{AcctPool{sh, sb, bs}})

# Atomic pop: removes the entire top PoolBatch (ContractReceive + all descendants).
def Batches.drop_one_block_nonatomic(+top: PoolBatch, +rest: +List<PoolBatch>) -> +List<PoolBatch>:
  match top:
    case PoolBatch{bid, ph, blks}:
      +trimmed = Blocks.drop_last(blks)
      Bool.pick(+List<PoolBatch>, Nat.is_gt(Blocks.len(trimmed), 0n), Con{PoolBatch{bid, ph, trimmed}, rest}, rest)

def AcctPool.pop(+ap: AcctPool) -> AcctPool:
  match ap:
    case AcctPool{sh, sb, Nil{}}:
      AcctPool{sh, sb, Nil{}}
    case AcctPool{sh, sb, Con{top, rest}}:
      AcctPool{sh, sb, rest}

# Atomic rebase on momentum insertion:
# 1. Drops confirmed bottom batches whose end_h <= new_stable_h.
# 2. Walks surviving batches oldest-to-newest, keeping whole batches that
#    chain contiguously from new_stable_h, have ack_h <= mom_frontier_h,
#    and fit within new_stable_bal.
def Batches.drop_confirmed(+asc: +List<PoolBatch>, +new_sh: Nat) -> +List<PoolBatch>:
  match asc:
    case Nil{}:
      Nil{}
    case Con{b, t}:
      Bool.pick(+List<PoolBatch>, Nat.is_le(Batch.end_h(b), new_sh), Batches.drop_confirmed(t, new_sh), Con{b, t})

def Batches.take_valid_suffix(+asc: +List<PoolBatch>, +cur_h: Nat, +new_sb: Nat, +mom_fh: Nat, +acc: +List<PoolBatch>, +acc_spend: Nat) -> +List<PoolBatch>:
  match asc:
    case Nil{}:
      acc
    case Con{b, t}:
      +wf_b = Batch.well_formed(b)
      +contig = Nat.is_eq(Batch.prev_h(b), cur_h)
      +ack_ok = Batch.all_ack_le(b, mom_fh)
      +next_spend = Nat.add(acc_spend, Batch.spend(b))
      +bal_ok = Nat.is_le(next_spend, new_sb)
      +keep = Bool.and(wf_b, Bool.and(contig, Bool.and(ack_ok, bal_ok)))
      Bool.pick(+List<PoolBatch>, keep, Batches.take_valid_suffix(t, Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, next_spend), acc)

def AcctPool.rebase(+ap: AcctPool, +new_sh: Nat, +new_sb: Nat, +mom_fh: Nat) -> AcctPool:
  match ap:
    case AcctPool{sh, sb, bs}:
      +asc = Batches.rev(bs, Nil{})
      +rem = Batches.drop_confirmed(asc, new_sh)
      +kept = Batches.take_valid_suffix(rem, new_sh, new_sb, mom_fh, Nil{}, 0n)
      AcctPool{new_sh, new_sb, kept}

def AcctPool.apply_action(+ap: AcctPool, +act: PoolAction) -> AcctPool:
  match act:
    case PAInsert{b, force}:
      PoolStepOut.pool(AcctPool.insert(ap, b, force))
    case PAPop{}:
      AcctPool.pop(ap)
    case PARebase{nsh, nsb, mfh}:
      AcctPool.rebase(ap, nsh, nsb, mfh)

def AcctPool.run_actions(+acts: +List<PoolAction>, +ap: AcctPool) -> AcctPool:
  match acts:
    case Nil{}:
      ap
    case Con{a, t}:
      AcctPool.run_actions(t, AcctPool.apply_action(ap, a))

# =============================================================================
# 2. AcknowledgementRequirement (go-zenon chain/acknowledgement_recency.go)
#    NO max_age bound; per-spork cache-active freshness with delayed activation
# =============================================================================

type HashHeight is Data:
  HashHeight{hash: Nat, height: Nat}

type CanonEntry is Data:
  CanonEntry{height: Nat, hash: Nat}

# Per-spork record modeling delayed activation (acknowledgement_recency.go:51-55):
#   - enforced at parent P iff activated && enforcement_h <= P.height
#   - cache-active at ack M iff activated && cache_active_h <= M.height && enforcement_h <= M.height
#     (where cache_active_h >= enforcement_h when activation record lands later in ChainCache)
type SporkRec is Data:
  SporkRec{
    id: Nat,
    activated: Bool,
    enforcement_h: Nat,
    cache_active_h: Nat
  }

type AckOutcome is Data:
  AckOk{}
  ErrNotCanonical{}
  ErrStaleSpork{}

type AckConfig is Data:
  AckConfig{
    parent: HashHeight,
    dp_spork_id: Nat,
    sporks: +List<SporkRec>,
    chain: +List<CanonEntry>
  }

type FilterBlock is Data:
  FilterBlock{addr: Nat, height: Nat, is_embedded: Bool, ack: HashHeight}

type AddrCut is Data:
  AddrCut{addr: Nat, cut_h: Nat}

def HashHeight.is_eq(+a: HashHeight, +b: HashHeight) -> Bool:
  match a b:
    case HashHeight{ah, aht} HashHeight{bh, bht}:
      Bool.and(Nat.is_eq(ah, bh), Nat.is_eq(aht, bht))

def Canon.get(+cs: +List<CanonEntry>, +h: Nat) -> Maybe<&2, Nat>:
  match cs:
    case Nil{}:
      None{}
    case Con{CanonEntry{ch, hash}, t}:
      Bool.pick(Maybe<&2, Nat>, Nat.is_eq(ch, h), Some{hash}, Canon.get(t, h))

def Canon.matches.go(+m: Maybe<&2, Nat>, +want: Nat) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{h}:
      Nat.is_eq(h, want)

def Canon.matches(+cs: +List<CanonEntry>, +h: Nat, +hash: Nat) -> Bool:
  Canon.matches.go(Canon.get(cs, h), hash)

def SporkRec.is_enforced_at(+s: SporkRec, +h: Nat) -> Bool:
  match s:
    case SporkRec{_, act, enf_h, _}:
      Bool.and(act, Nat.is_le(enf_h, h))

# B2 + B5: Exact ChainCache spork-active check (go-zenon chain/cache/spork.go:19-34):
# requires ack_h > 1 (height-1 cache rule), activated, cache_active_h <= ack_h,
# AND enforcement_h <= ack_h (an enforcement-height-only check misses delayed activation).
def SporkRec.cache_active_at(+s: SporkRec, +ack_h: Nat) -> Bool:
  match s:
    case SporkRec{_, act, enf_h, cache_h}:
      Bool.and(Nat.is_gt(ack_h, 1n), Bool.and(act, Bool.and(Nat.is_le(cache_h, ack_h), Nat.is_le(enf_h, ack_h))))

def Sporks.has_enforced(+ss: +List<SporkRec>, +want_id: Nat, +ph: Nat) -> Bool:
  match ss:
    case Nil{}:
      False{}
    case Con{SporkRec{id, act, enf_h, cache_h}, t}:
      +hit = Bool.and(Nat.is_eq(id, want_id), SporkRec.is_enforced_at(SporkRec{id, act, enf_h, cache_h}, ph))
      Bool.or(hit, Sporks.has_enforced(t, want_id, ph))

# True iff EVERY spork enforced at parent height `ph` is cache-active at `ack_h`.
def Sporks.all_enforced_active_at(+ss: +List<SporkRec>, +ph: Nat, +ack_h: Nat) -> Bool:
  match ss:
    case Nil{}:
      True{}
    case Con{s, t}:
      +req = SporkRec.is_enforced_at(s, ph)
      +ok_s = Bool.pick(Bool, req, SporkRec.cache_active_at(s, ack_h), True{})
      Bool.and(ok_s, Sporks.all_enforced_active_at(t, ph, ack_h))

# Active iff parent.height > 1 (Height-1/genesis rule) AND DynamicPlasmaSpork
# is activated with enforcement_h <= parent.height.
def AckReq.is_active(+cfg: AckConfig) -> Bool:
  match cfg:
    case AckConfig{HashHeight{_, ph}, dp_id, ss, _}:
      Bool.and(Nat.is_gt(ph, 1n), Sporks.has_enforced(ss, dp_id, ph))

# Exact go-zenon AcknowledgementRequirement.evaluate (lines 152-183):
#   1. ack == parent -> AckOk{}
#   2. ack.height > parent.height -> ErrNotCanonical{}
#   3. canonical hash at ack.height != ack.hash -> ErrNotCanonical{}
#   4. any spork enforced at parent is not cache-active at ack.height -> ErrStaleSpork{}
#   5. otherwise -> AckOk{} (NO age bound!)
def AckReq.check_user.go(+phash: Nat, +ph: Nat, +ss: +List<SporkRec>, +chain: +List<CanonEntry>, +ahash: Nat, +ah: Nat) -> AckOutcome:
  +same_parent = Bool.and(Nat.is_eq(ahash, phash), Nat.is_eq(ah, ph))
  +above_parent = Nat.is_gt(ah, ph)
  +canon_ok = Canon.matches(chain, ah, ahash)
  +sporks_ok = Sporks.all_enforced_active_at(ss, ph, ah)
  Bool.pick(AckOutcome, same_parent, AckOk{},
    Bool.pick(AckOutcome, above_parent, ErrNotCanonical{},
      Bool.pick(AckOutcome, canon_ok,
        Bool.pick(AckOutcome, sporks_ok, AckOk{}, ErrStaleSpork{}),
        ErrNotCanonical{})))

def AckReq.check_user(+cfg: AckConfig, +ack: HashHeight) -> AckOutcome:
  match cfg ack:
    case AckConfig{HashHeight{phash, ph}, _, ss, chain} HashHeight{ahash, ah}:
      AckReq.check_user.go(phash, ph, ss, chain, ahash, ah)

def AckReq.check(+cfg: AckConfig, +is_embedded: Bool, +ack: HashHeight) -> AckOutcome:
  Bool.pick(AckOutcome, is_embedded, AckOk{},
    Bool.pick(AckOutcome, AckReq.is_active(cfg), AckReq.check_user(cfg, ack), AckOk{}))

def AckOutcome.is_ok(+o: AckOutcome) -> Bool:
  match o:
    case AckOk{}:
      True{}
    case _:
      False{}

# Per-account prefix-cut filter (acknowledgement_recency.go:191-225):
# drops each account's lowest failing user block and every block of that
# account at height >= cut while preserving relative order.
def Cuts.get(+cs: +List<AddrCut>, +addr: Nat) -> Maybe<&2, Nat>:
  match cs:
    case Nil{}:
      None{}
    case Con{AddrCut{a, ch}, t}:
      Bool.pick(Maybe<&2, Nat>, Nat.is_eq(a, addr), Some{ch}, Cuts.get(t, addr))

def Cuts.min_nat(+a: Nat, +b: Nat) -> Nat:
  Bool.pick(Nat, Nat.is_lt(a, b), a, b)

def Cuts.record(+cs: +List<AddrCut>, +addr: Nat, +h: Nat) -> +List<AddrCut>:
  match cs:
    case Nil{}:
      [AddrCut{addr, h}]
    case Con{AddrCut{a, ch}, t}:
      Bool.pick(+List<AddrCut>, Nat.is_eq(a, addr), Con{AddrCut{a, Cuts.min_nat(h, ch)}, t}, Con{AddrCut{a, ch}, Cuts.record(t, addr, h)})

def AckReq.find_cuts(+cfg: AckConfig, +bs: +List<FilterBlock>, +cuts: +List<AddrCut>) -> +List<AddrCut>:
  match bs:
    case Nil{}:
      cuts
    case Con{FilterBlock{addr, h, emb, ack}, t}:
      +ok = AckOutcome.is_ok(AckReq.check(cfg, emb, ack))
      +next_cuts = Bool.pick(+List<AddrCut>, ok, cuts, Cuts.record(cuts, addr, h))
      AckReq.find_cuts(cfg, t, next_cuts)

def AckReq.keep_block(+cut: Maybe<&2, Nat>, +h: Nat) -> Bool:
  match cut:
    case None{}:
      True{}
    case Some{ch}:
      Nat.is_lt(h, ch)

def AckReq.apply_cuts(+bs: +List<FilterBlock>, +cuts: +List<AddrCut>) -> +List<FilterBlock>:
  match bs:
    case Nil{}:
      Nil{}
    case Con{FilterBlock{addr, h, emb, ack}, t}:
      +keep = AckReq.keep_block(Cuts.get(cuts, addr), h)
      Bool.pick(+List<FilterBlock>, keep, Con{FilterBlock{addr, h, emb, ack}, AckReq.apply_cuts(t, cuts)}, AckReq.apply_cuts(t, cuts))

def AckReq.filter(+cfg: AckConfig, +bs: +List<FilterBlock>) -> +List<FilterBlock>:
  +cuts = AckReq.find_cuts(cfg, bs, Nil{})
  AckReq.apply_cuts(bs, cuts)

# =============================================================================
# 3. Multi-Account PoolSystem: uncommitted_count == 0 IBD Fast-Path & StableView
# =============================================================================

type StableAcct is Data:
  StableAcct{addr: Nat, height: Nat, hash: Nat, bal: Nat}

type AcctMgrEntry is Data:
  AcctMgrEntry{addr: Nat, pool: AcctPool}

type MomUpdate is Data:
  MomUpdate{addr: Nat, new_h: Nat, new_hash: Nat, new_bal: Nat, batch: PoolBatch}

type PoolSystem is Data:
  PoolSystem{
    stable: +List<StableAcct>,
    managers: +List<AcctMgrEntry>,
    uncommitted_count: Nat,
    mom_frontier_h: Nat
  }

type AcctView is Data:
  ViewStable{height: Nat, hash: Nat, bal: Nat}
  ViewPooled{height: Nat, bal: Nat, pending_blocks: Nat}

type ReadOutcome is Data:
  ReadOutcome{view: AcctView, pool: PoolSystem}

type SysAction is Data:
  SAInsert{addr: Nat, batch: PoolBatch, force: Bool}
  SAPop{addr: Nat}
  SACommit{updates: +List<MomUpdate>, mom_h: Nat, ok: Bool}

def StableAcct.height_of(+sa: StableAcct) -> Nat:
  match sa:
    case StableAcct{_, h, _, _}:
      h

def StableMap.get(+st: +List<StableAcct>, +addr: Nat) -> StableAcct:
  match st:
    case Nil{}:
      StableAcct{addr, 0n, 0n, 0n}
    case Con{StableAcct{a, h, hash, bal}, t}:
      Bool.pick(StableAcct, Nat.is_eq(a, addr), StableAcct{a, h, hash, bal}, StableMap.get(t, addr))

def StableMap.del(+st: +List<StableAcct>, +addr: Nat) -> +List<StableAcct>:
  match st:
    case Nil{}:
      Nil{}
    case Con{StableAcct{a, h, hash, bal}, t}:
      Bool.pick(+List<StableAcct>, Nat.is_eq(a, addr), StableMap.del(t, addr), Con{StableAcct{a, h, hash, bal}, StableMap.del(t, addr)})

def StableMap.set(+st: +List<StableAcct>, +addr: Nat, +h: Nat, +hash: Nat, +bal: Nat) -> +List<StableAcct>:
  Con{StableAcct{addr, h, hash, bal}, StableMap.del(st, addr)}

def StableMap.apply_updates(+ups: +List<MomUpdate>, +st: +List<StableAcct>) -> +List<StableAcct>:
  match ups:
    case Nil{}:
      st
    case Con{MomUpdate{addr, nh, nhash, nbal, _}, t}:
      StableMap.apply_updates(t, StableMap.set(st, addr, nh, nhash, nbal))

def Mgrs.get(+ms: +List<AcctMgrEntry>, +addr: Nat) -> Maybe<&2, AcctPool>:
  match ms:
    case Nil{}:
      None{}
    case Con{AcctMgrEntry{a, p}, t}:
      Bool.pick(Maybe<&2, AcctPool>, Nat.is_eq(a, addr), Some{p}, Mgrs.get(t, addr))

def Mgrs.del(+ms: +List<AcctMgrEntry>, +addr: Nat) -> +List<AcctMgrEntry>:
  match ms:
    case Nil{}:
      Nil{}
    case Con{AcctMgrEntry{a, p}, t}:
      Bool.pick(+List<AcctMgrEntry>, Nat.is_eq(a, addr), Mgrs.del(t, addr), Con{AcctMgrEntry{a, p}, Mgrs.del(t, addr)})

def Mgrs.put_nonempty(+ms: +List<AcctMgrEntry>, +addr: Nat, +p: AcctPool) -> +List<AcctMgrEntry>:
  +rest = Mgrs.del(ms, addr)
  Bool.pick(+List<AcctMgrEntry>, Nat.is_gt(AcctPool.block_count(p), 0n), Con{AcctMgrEntry{addr, p}, rest}, rest)

def Mgrs.len(+ms: +List<AcctMgrEntry>) -> Nat:
  match ms:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Mgrs.len(t)

def Mgrs.count_blocks(+ms: +List<AcctMgrEntry>) -> Nat:
  match ms:
    case Nil{}:
      0n
    case Con{AcctMgrEntry{_, p}, t}:
      Nat.add(AcctPool.block_count(p), Mgrs.count_blocks(t))

def Mgrs.all_nonempty(+ms: +List<AcctMgrEntry>) -> Bool:
  match ms:
    case Nil{}:
      True{}
    case Con{AcctMgrEntry{_, p}, t}:
      Bool.and(Nat.is_gt(AcctPool.block_count(p), 0n), Mgrs.all_nonempty(t))

# Every pending batch in every pooled manager has end_h <= new_stable[addr].height.
def Mgrs.all_batches_confirmed_by(+ms: +List<AcctMgrEntry>, +st: +List<StableAcct>) -> Bool:
  match ms:
    case Nil{}:
      True{}
    case Con{AcctMgrEntry{addr, p}, t}:
      Bool.and(Batches.all_end_le(AcctPool.batches_of(p), StableAcct.height_of(StableMap.get(st, addr))), Mgrs.all_batches_confirmed_by(t, st))

def Updates.confirmed_by(+ups: +List<MomUpdate>, +st: +List<StableAcct>) -> Bool:
  match ups:
    case Nil{}:
      True{}
    case Con{MomUpdate{addr, _, _, _, b}, t}:
      Bool.and(Nat.is_le(Batch.end_h(b), StableAcct.height_of(StableMap.get(st, addr))), Updates.confirmed_by(t, st))

def PoolSystem.init(+st: +List<StableAcct>, +mom_fh: Nat) -> PoolSystem:
  PoolSystem{st, Nil{}, 0n, mom_fh}

def PoolSystem.uncommitted_count_of(+ps: PoolSystem) -> Nat:
  match ps:
    case PoolSystem{_, _, cnt, _}:
      cnt

def PoolSystem.managers_of(+ps: PoolSystem) -> +List<AcctMgrEntry>:
  match ps:
    case PoolSystem{_, ms, _, _}:
      ms

def PoolSystem.well_formed(+ps: PoolSystem) -> Bool:
  match ps:
    case PoolSystem{_, ms, cnt, _}:
      Bool.and(Nat.is_eq(cnt, Mgrs.count_blocks(ms)), Mgrs.all_nonempty(ms))

def PoolSystem.lookup_or_stable.go(+m: Maybe<&2, AcctPool>, +sa: StableAcct) -> AcctPool:
  match m sa:
    case Some{p} _:
      p
    case None{} StableAcct{_, sh, _, sb}:
      AcctPool.init(sh, sb)

def PoolSystem.lookup_or_stable(+st: +List<StableAcct>, +ms: +List<AcctMgrEntry>, +addr: Nat) -> AcctPool:
  PoolSystem.lookup_or_stable.go(Mgrs.get(ms, addr), StableMap.get(st, addr))

def PoolSystem.alloc_empty_mgr(+ps: PoolSystem, +addr: Nat, +sh: Nat, +sb: Nat) -> PoolSystem:
  match ps:
    case PoolSystem{st, ms, cnt, mfh}:
      PoolSystem{st, Con{AcctMgrEntry{addr, AcctPool.init(sh, sb)}, ms}, cnt, mfh}

# Read-only account lookup returning (AcctView, resulting PoolSystem):
# on a miss (None{}), returns ViewStable directly WITHOUT mutating managers!
def PoolSystem.read_account.go(+m: Maybe<&2, AcctPool>, +sa: StableAcct, +ps: PoolSystem, +addr: Nat) -> ReadOutcome:
  match m sa:
    case None{} StableAcct{_, sh, shash, sb}:
      ReadOutcome{ViewStable{sh, shash, sb}, ps}
    case Some{p} StableAcct{_, sh, shash, sb}:
      +cnt = AcctPool.block_count(p)
      ReadOutcome{Bool.pick(AcctView, Nat.is_gt(cnt, 0n), ViewPooled{AcctPool.frontier_h(p), AcctPool.avail_bal(p), cnt}, ViewStable{sh, shash, sb}), ps}

def PoolSystem.read_account(+ps: PoolSystem, +addr: Nat) -> ReadOutcome:
  match ps:
    case PoolSystem{st, ms, cnt, mfh}:
      PoolSystem.read_account.go(Mgrs.get(ms, addr), StableMap.get(st, addr), PoolSystem{st, ms, cnt, mfh}, addr)

def ReadOutcome.view_of(+ro: ReadOutcome) -> AcctView:
  match ro:
    case ReadOutcome{v, _}:
      v

def ReadOutcome.pool_of(+ro: ReadOutcome) -> PoolSystem:
  match ro:
    case ReadOutcome{_, p}:
      p

def PoolSystem.account_view(+ps: PoolSystem, +addr: Nat) -> AcctView:
  ReadOutcome.view_of(PoolSystem.read_account(ps, addr))

def PoolSystem.insert(+ps: PoolSystem, +addr: Nat, +b: PoolBatch, +force: Bool) -> PoolSystem:
  match ps:
    case PoolSystem{st, ms, cnt, mfh}:
      +cur = PoolSystem.lookup_or_stable(st, ms, addr)
      +next = PoolStepOut.pool(AcctPool.insert(cur, b, force))
      +ms2 = Mgrs.put_nonempty(ms, addr, next)
      PoolSystem{st, ms2, Mgrs.count_blocks(ms2), mfh}

def PoolSystem.pop(+ps: PoolSystem, +addr: Nat) -> PoolSystem:
  match ps:
    case PoolSystem{st, ms, cnt, mfh}:
      +cur = PoolSystem.lookup_or_stable(st, ms, addr)
      +next = AcctPool.pop(cur)
      +ms2 = Mgrs.put_nonempty(ms, addr, next)
      PoolSystem{st, ms2, Mgrs.count_blocks(ms2), mfh}

def PoolSystem.force_add_all(+ups: +List<MomUpdate>, +ps: PoolSystem) -> PoolSystem:
  match ups:
    case Nil{}:
      ps
    case Con{MomUpdate{addr, _, _, _, b}, t}:
      PoolSystem.force_add_all(t, PoolSystem.insert(ps, addr, b, True{}))

def PoolSystem.rebuild_one(+addr: Nat, +p: AcctPool, +sa: StableAcct, +mom_h: Nat, +rest: +List<AcctMgrEntry>) -> +List<AcctMgrEntry>:
  match sa:
    case StableAcct{_, nsh, _, nsb}:
      +all_confirmed = Nat.is_le(AcctPool.frontier_h(p), nsh)
      +rebased = AcctPool.rebase(p, nsh, nsb, mom_h)
      Bool.pick(+List<AcctMgrEntry>, all_confirmed, rest, Mgrs.put_nonempty(rest, addr, rebased))

def PoolSystem.rebuild_mgrs(+ms: +List<AcctMgrEntry>, +new_st: +List<StableAcct>, +mom_h: Nat) -> +List<AcctMgrEntry>:
  match ms:
    case Nil{}:
      Nil{}
    case Con{AcctMgrEntry{addr, p}, t}:
      +sa = StableMap.get(new_st, addr)
      +rest = PoolSystem.rebuild_mgrs(t, new_st, mom_h)
      PoolSystem.rebuild_one(addr, p, sa, mom_h, rest)

def PoolSystem.restore_snapshot(+after_force: PoolSystem, +snap_ms: +List<AcctMgrEntry>, +snap_cnt: Nat) -> PoolSystem:
  match after_force:
    case PoolSystem{st, _, _, mfh}:
      PoolSystem{st, snap_ms, snap_cnt, mfh}

# Full slow path under momentum validation outcome `ok`:
#   snapshot_uncommitted -> force_add_all ->
#     if ok == True:  apply stable updates & rebuild_mgrs (retaining pending blocks > new_stable_h)
#     if ok == False: restore_snapshot (reverting all force_add_all pool mutations)
def PoolSystem.commit_momentum_slow(+ps: PoolSystem, +ups: +List<MomUpdate>, +mom_h: Nat, +ok: Bool) -> PoolSystem:
  match ps ok:
    case PoolSystem{st, ms, cnt, mfh} False{}:
      PoolSystem.restore_snapshot(PoolSystem.force_add_all(ups, PoolSystem{st, ms, cnt, mfh}), ms, cnt)
    case PoolSystem{st, ms, cnt, mfh} True{}:
      +after_force = PoolSystem.force_add_all(ups, PoolSystem{st, ms, cnt, mfh})
      +new_st = StableMap.apply_updates(ups, st)
      +new_ms = PoolSystem.rebuild_mgrs(PoolSystem.managers_of(after_force), new_st, mom_h)
      PoolSystem{new_st, new_ms, Mgrs.count_blocks(new_ms), mom_h}

# IBD fast-path (uncommitted_count == 0): skips snapshot_uncommitted, force_add_all,
# and manager rebuild when uncommitted_count == 0; falls back to slow path otherwise.
def PoolSystem.commit_momentum_fast.ibd(+ps: PoolSystem, +ups: +List<MomUpdate>, +mom_h: Nat, +ok: Bool) -> PoolSystem:
  match ps ok:
    case PoolSystem{st, ms, cnt, mfh} False{}:
      PoolSystem{st, ms, cnt, mfh}
    case PoolSystem{st, ms, cnt, mfh} True{}:
      +new_st = StableMap.apply_updates(ups, st)
      PoolSystem{new_st, Nil{}, 0n, mom_h}

def PoolSystem.commit_momentum_fast(+ps: PoolSystem, +ups: +List<MomUpdate>, +mom_h: Nat, +ok: Bool) -> PoolSystem:
  match ps:
    case PoolSystem{st, ms, cnt, mfh}:
      Bool.pick(PoolSystem, Nat.is_eq(cnt, 0n), PoolSystem.commit_momentum_fast.ibd(PoolSystem{st, ms, cnt, mfh}, ups, mom_h, ok), PoolSystem.commit_momentum_slow(PoolSystem{st, ms, cnt, mfh}, ups, mom_h, ok))

def PoolSystem.apply_action(+ps: PoolSystem, +act: SysAction) -> PoolSystem:
  match act:
    case SAInsert{addr, b, force}:
      PoolSystem.insert(ps, addr, b, force)
    case SAPop{addr}:
      PoolSystem.pop(ps, addr)
    case SACommit{ups, mh, ok}:
      PoolSystem.commit_momentum_fast(ps, ups, mh, ok)

def PoolSystem.run_actions(+acts: +List<SysAction>, +ps: PoolSystem) -> PoolSystem:
  match acts:
    case Nil{}:
      ps
    case Con{a, t}:
      PoolSystem.run_actions(t, PoolSystem.apply_action(ps, a))

# =============================================================================
# Trace query envelope (consumed by trace.bend for Rust differential testing)
# =============================================================================

type Query is Data:
  QPool{stable_h: Nat, stable_bal: Nat, actions: +List<PoolAction>}
  QAck{cfg: AckConfig, blocks: +List<FilterBlock>}
  QIbd{ps: PoolSystem, updates: +List<MomUpdate>, mom_h: Nat, ok: Bool, query_addrs: +List<Nat>}
