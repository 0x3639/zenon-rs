import Base
import ./selector_rpc.bend as M

# 16 universal laws for Phase 7 momentum content selection
# (go-zenon pillar/content_selector.go) and the JSON-RPC 2.0 batch caps
# (go-zenon-v1 internal/rpc/batch.go, zenon-node rpc/server/{json,handler}.rs).

# =============================================================================
# Helpers
# =============================================================================

def Blks.hashes(+xs: +List<M.Blk>) -> +List<Nat>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{b, t}:
      Con{M.Blk.hash(b), Blks.hashes(t)}

# Every committed user block met the Dynamic Plasma price floor
# (embedded-address blocks are exempt: ValidPrice is always true for them).
def Price.all_ok(+xs: +List<M.Blk>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{M.Blk{_, _, _, c, _, _, _, pok, _, _, _, _, _}, t}:
      Bool.and(Bool.or(c, pok), Price.all_ok(t))

# Dangling-ContractSend check over a committed list: `pending` is True while a
# ContractSend has been seen without the ContractReceive that must follow it.
# A user block or the end of the list with a pending send is a violation.
def Dangle.go(+xs: +List<M.Blk>, +pending: Bool) -> Bool:
  match xs:
    case Nil{}:
      Bool.not(pending)
    case Con{M.Blk{_, _, _, True{}, True{}, _, _, _, _, _, _, _, _}, t}:
      Dangle.go(t, True{})
    case Con{M.Blk{_, _, _, True{}, False{}, _, _, _, _, _, _, _, _}, t}:
      Dangle.go(t, False{})
    case Con{M.Blk{_, _, _, False{}, _, _, _, _, _, _, _, _, _}, t}:
      Bool.and(Bool.not(pending), Dangle.go(t, False{}))

# Every block's address is in the skipped set.
def Blks.all_marked(+xs: +List<M.Blk>, +s: +List<Nat>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{b, t}:
      Bool.and(M.Addrs.mem(M.Blk.addr(b), s), Blks.all_marked(t, s))

# No block of the list belongs to address `a`.
def Addr.none(+a: Nat, +xs: +List<M.Blk>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{b, t}:
      Bool.and(Bool.not(Nat.is_eq(M.Blk.addr(b), a)), Addr.none(a, t))

def Addr.count.go(+hit: Bool, +n: Nat) -> Nat:
  match hit:
    case True{}:
      1n+n
    case False{}:
      n

# Number of blocks of address `a` in the list.
def Addr.count(+a: Nat, +xs: +List<M.Blk>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{b, t}:
      Addr.count.go(Nat.is_eq(M.Blk.addr(b), a), Addr.count(a, t))

# A user block (height, hash, value; base plasma 1, valid price, sizes 1, lower bound 0).
def ub(+a: Nat, +h: Nat, +hs: Nat, +v: Nat) -> M.Blk:
  M.Blk{a, h, hs, False{}, False{}, v, 1n, True{}, 0n, 1n, 1n, 1n, True{}}

# A contract (embedded-address) block: ContractSend iff `s`.
def cb(+a: Nat, +h: Nat, +hs: Nat, +s: Bool) -> M.Blk:
  M.Blk{a, h, hs, True{}, s, 0n, 0n, True{}, 0n, 1n, 1n, 1n, True{}}

def scen_cfg() -> M.Cfg:
  M.Cfg{0n, 100n, 100n, 100n, 1n}

# Address 1's first block `a1` is skipped; its next block (valid) and the two
# blocks of address 2 follow.
def scen(+a1: M.Blk, +ha2: Nat, +hb1: Nat, +hb2: Nat) -> +List<Nat>:
  Blks.hashes(M.Sel.filter(scen_cfg(), [a1, ub(1n, 2n, ha2, 1n), ub(2n, 1n, hb1, 1n), ub(2n, 2n, hb2, 1n)]))

def is_reject_too_large(+o: M.RpcOut) -> Bool:
  match o:
    case M.RpcRejectTooLarge{}:
      True{}
    case _:
      False{}

def item_cap_ok(+over: Bool, +o: M.RpcOut) -> Bool:
  match over:
    case True{}:
      is_reject_too_large(o)
    case False{}:
      Bool.not(is_reject_too_large(o))

def ExecOut.answers(+o: M.ExecOut) -> +List<M.RpcAns>:
  match o:
    case M.ExecOut{a, _}:
      a

# Σ of what the answers add to the reply over the whole batch, starting from `acc`.
def Pay.fold(+xs: +List<M.RpcItem>, +acc: Nat) -> Nat:
  match xs:
    case Nil{}:
      acc
    case Con{it, t}:
      Pay.fold(t, Nat.add(acc, M.Rpc.payload(it)))

# The answers of an unbounded run.
def Rpc.all_answers(+xs: +List<M.RpcItem>) -> +List<M.RpcAns>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{it, t}:
      M.Ans.app(M.Rpc.answers_of(it), Rpc.all_answers(t))

def Rpc.all_executes(+xs: +List<M.RpcItem>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{it, t}:
      Nat.add(M.Rpc.executes(it), Rpc.all_executes(t))

# True iff every answer is the -32003 error.
def Ans.all_too_large(+xs: +List<M.RpcAns>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{M.AErr{_, M.CodeResponseTooLarge{}}, t}:
      Ans.all_too_large(t)
    case Con{M.ANull{M.CodeResponseTooLarge{}}, t}:
      Ans.all_too_large(t)
    case Con{_, _}:
      False{}

# =============================================================================
# S1 Laws (1-2): Ordering
# =============================================================================

# Law 1: On an exact Dynamic Plasma price tie, the ContentSelector emits the
# block with the strictly LARGER hash first (bytes.Compare(a.Hash, b.Hash) > 0),
# while AccountPool same-height replacement prefers the strictly SMALLER hash.
law selector_price_tie_larger_hash_first_vs_pool_smaller_hash:
  for +a: M.Blk
  for +b: M.Blk
  for +tie: {M.Dp.higher_price(a, b) == EQ{} : Cmp}
  {(M.Sel.prefers(a, b), M.Pool.replaces(a, b)) == (Nat.is_gt(M.Blk.hash(a), M.Blk.hash(b)), Nat.is_lt(M.Blk.hash(a), M.Blk.hash(b))) : Bool & Bool}

# Law 2: Embedded-address groups come first (whole, height-ascending), then user
# groups are k-way merged by price over each address's current head: a cheaper
# descendant (A@2) yields to another address's head (B@1) but never precedes its
# own ancestor (A@1). Holds for every choice of block hashes.
law selector_contract_groups_first_then_price_merge_by_height:
  for +h1: Nat
  for +h2: Nat
  for +h3: Nat
  for +h4: Nat
  for +h5: Nat
  xs = {[ub(1n, 2n, h1, 1n), cb(9n, 2n, h2, False{}), ub(2n, 1n, h3, 5n), ub(1n, 1n, h4, 10n), cb(9n, 1n, h5, True{})] : +List<M.Blk>}
  {M.Sort.content(xs) == [cb(9n, 1n, h5, True{}), cb(9n, 2n, h2, False{}), ub(1n, 1n, h4, 10n), ub(2n, 1n, h3, 5n), ub(1n, 2n, h1, 1n)] : +List<M.Blk>}

# =============================================================================
# S2 Laws (3-8): The Five Consensus Budgets & No Dangling ContractSend
# =============================================================================

# Law 3: RLP wire budget: worst-case header + list-prefix allowance + Σ
# (wireSize + contentEntrySize) of the committed blocks never exceeds
# MaxDetailedMomentumWireSize (whenever the empty momentum itself fits).
law selector_wire_budget_never_exceeded:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +xs: +List<M.Blk>
  for +fits: {Nat.is_le(start, mw) == True{} : Bool}
  {Nat.is_le(M.Wire.fold(M.Sel.filter(M.Cfg{start, mw, mp, mpl, mc}, xs), start), mw) == True{} : Bool}

# Law 4: Protobuf budget: Σ blockProtoSize of the committed blocks never exceeds
# MaxMomentumContentBytes.
law selector_proto_budget_never_exceeded:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +xs: +List<M.Blk>
  {Nat.is_le(M.Proto.fold(M.Sel.filter(M.Cfg{start, mw, mp, mpl, mc}, xs), 0n), mp) == True{} : Bool}

# Law 5: Base plasma budget: Σ BasePlasma of the committed user blocks never
# exceeds MaxBasePlasmaInMomentum.
law selector_base_plasma_budget_never_exceeded:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +xs: +List<M.Blk>
  {Nat.is_le(M.Plasma.fold(M.Sel.filter(M.Cfg{start, mw, mp, mpl, mc}, xs), 0n), mpl) == True{} : Bool}

# Law 6: Contract-block budget: the number of committed embedded-address blocks
# never exceeds MaxContractBlocksInMomentum.
law selector_contract_block_budget_never_exceeded:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +xs: +List<M.Blk>
  {Nat.is_le(M.CCount.fold(M.Sel.filter(M.Cfg{start, mw, mp, mpl, mc}, xs), 0n), mc) == True{} : Bool}

# Law 7: Price floor: every committed user block passed dp.ValidPrice.
law selector_commits_only_valid_price_blocks:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +xs: +List<M.Blk>
  {Price.all_ok(M.Sel.filter(M.Cfg{start, mw, mp, mpl, mc}, xs)) == True{} : Bool}

# Law 8: Atomic contract batches: every committed ContractSend is followed by its
# batch's ContractReceive before any user block or the end of the content; a
# pending ContractSend suffix is never committed.
law selector_never_commits_dangling_contract_send:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +xs: +List<M.Blk>
  {Dangle.go(M.Sel.filter(M.Cfg{start, mw, mp, mpl, mc}, xs), False{}) == True{} : Bool}

# =============================================================================
# S3 Laws (9-12): Whole-Batch Drops & skippedAddresses Contiguity
# =============================================================================

# Law 9: A ContractReceive whose batch would push len(contractBatch) +
# contractBlockCount over MaxContractBlocksInMomentum drops the WHOLE batch
# (nothing committed, batch cleared) and poisons every address it holds.
law selector_contract_batch_over_count_cap_dropped_whole_and_poisoned:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +out: +List<M.Blk>
  for +batch: +List<M.Blk>
  for +skipped: +List<Nat>
  for +a: Nat
  for +h: Nat
  for +hs: Nat
  for +v: Nat
  for +bp: Nat
  for +pok: Bool
  for +lw: Nat
  for +w: Nat
  for +e: Nat
  for +p: Nat
  for +enc: Bool
  for +fresh: {M.Addrs.mem(a, skipped) == False{} : Bool}
  for +over: {Nat.is_gt(Nat.add(M.Blks.len(M.Blks.app(batch, [M.Blk{a, h, hs, True{}, False{}, v, bp, pok, lw, w, e, p, enc}])), M.CCount.fold(out, 0n)), mc) == True{} : Bool}
  b = {M.Blk{a, h, hs, True{}, False{}, v, bp, pok, lw, w, e, p, enc} : M.Blk}
  nb = {M.Blks.app(batch, [b]) : +List<M.Blk>}
  {(M.Sel.step(M.Cfg{start, mw, mp, mpl, mc}, M.St{out, batch, skipped}, b), Blks.all_marked(nb, M.Addrs.mark(nb, skipped))) == (M.St{out, Nil{}, M.Addrs.mark(nb, skipped)}, True{}) : M.St & Bool}

# Law 10: A ContractReceive whose batch has an unencodable block, or would push
# the RLP wire size or the protobuf content size over its budget, drops the
# WHOLE batch and poisons every address it holds (never a partial commit).
law selector_contract_batch_over_byte_budget_dropped_whole_and_poisoned:
  for +start: Nat
  for +mw: Nat
  for +mp: Nat
  for +mpl: Nat
  for +mc: Nat
  for +out: +List<M.Blk>
  for +batch: +List<M.Blk>
  for +skipped: +List<Nat>
  for +a: Nat
  for +h: Nat
  for +hs: Nat
  for +v: Nat
  for +bp: Nat
  for +pok: Bool
  for +lw: Nat
  for +w: Nat
  for +e: Nat
  for +p: Nat
  for +enc: Bool
  for +fresh: {M.Addrs.mem(a, skipped) == False{} : Bool}
  for +over: {Bool.or(Bool.not(M.Blks.all_enc(M.Blks.app(batch, [M.Blk{a, h, hs, True{}, False{}, v, bp, pok, lw, w, e, p, enc}]))), Bool.or(Nat.is_gt(M.Wire.fold(M.Blks.app(batch, [M.Blk{a, h, hs, True{}, False{}, v, bp, pok, lw, w, e, p, enc}]), M.Wire.fold(out, start)), mw), Nat.is_gt(M.Proto.fold(M.Blks.app(batch, [M.Blk{a, h, hs, True{}, False{}, v, bp, pok, lw, w, e, p, enc}]), M.Proto.fold(out, 0n)), mp))) == True{} : Bool}
  b = {M.Blk{a, h, hs, True{}, False{}, v, bp, pok, lw, w, e, p, enc} : M.Blk}
  nb = {M.Blks.app(batch, [b]) : +List<M.Blk>}
  {(M.Sel.step(M.Cfg{start, mw, mp, mpl, mc}, M.St{out, batch, skipped}, b), Blks.all_marked(nb, M.Addrs.mark(nb, skipped))) == (M.St{out, Nil{}, M.Addrs.mark(nb, skipped)}, True{}) : M.St & Bool}

# Law 11: skippedAddresses height contiguity: once address `x` is skipped (and
# none of its blocks is pending in the contract batch), no later block of `x`
# is ever committed, whatever follows: the committed blocks of `x` stay exactly
# the prefix committed before it was skipped.
law selector_skipped_address_never_commits_again:
  for +x: Nat
  for +xs: +List<M.Blk>
  for +cfg: M.Cfg
  for +out: +List<M.Blk>
  for +batch: +List<M.Blk>
  for +skipped: +List<Nat>
  for +hx: {M.Addrs.mem(x, skipped) == True{} : Bool}
  for +hb: {Addr.none(x, batch) == True{} : Bool}
  {Nat.is_eq(Addr.count(x, M.St.out(M.Sel.go(xs, cfg, M.St{out, batch, skipped}))), Addr.count(x, out)) == True{} : Bool}

# Law 12: A skip for ANY reason (base plasma, price floor, wire lower bound,
# encoding failure, exact wire size, protobuf size, or a dropped contract batch)
# poisons exactly that address: its later valid block is skipped too, while the
# blocks of other addresses keep being committed. Holds for every hash choice.
law selector_any_skip_poisons_only_its_address:
  for +ha1: Nat
  for +ha2: Nat
  for +hb1: Nat
  for +hb2: Nat
  for +hc1: Nat
  for +hc2: Nat
  for +hc3: Nat
  s_plasma = scen(M.Blk{1n, 1n, ha1, False{}, False{}, 1n, 200n, True{}, 0n, 1n, 1n, 1n, True{}}, ha2, hb1, hb2)
  s_price = scen(M.Blk{1n, 1n, ha1, False{}, False{}, 1n, 1n, False{}, 0n, 1n, 1n, 1n, True{}}, ha2, hb1, hb2)
  s_lower = scen(M.Blk{1n, 1n, ha1, False{}, False{}, 1n, 1n, True{}, 200n, 1n, 1n, 1n, True{}}, ha2, hb1, hb2)
  s_enc = scen(M.Blk{1n, 1n, ha1, False{}, False{}, 1n, 1n, True{}, 0n, 1n, 1n, 1n, False{}}, ha2, hb1, hb2)
  s_wire = scen(M.Blk{1n, 1n, ha1, False{}, False{}, 1n, 1n, True{}, 0n, 200n, 1n, 1n, True{}}, ha2, hb1, hb2)
  s_proto = scen(M.Blk{1n, 1n, ha1, False{}, False{}, 1n, 1n, True{}, 0n, 1n, 1n, 200n, True{}}, ha2, hb1, hb2)
  s_batch = Blks.hashes(M.Sel.filter(scen_cfg(), [cb(9n, 1n, hc1, True{}), cb(9n, 2n, hc2, False{}), ub(2n, 1n, hb1, 1n), cb(9n, 3n, hc3, False{}), ub(2n, 2n, hb2, 1n)]))
  {(s_plasma, (s_price, (s_lower, (s_enc, (s_wire, (s_proto, s_batch)))))) == ([hb1, hb2], ([hb1, hb2], ([hb1, hb2], ([hb1, hb2], ([hb1, hb2], ([hb1, hb2], [hb1, hb2])))))) : +List<Nat> & +List<Nat> & +List<Nat> & +List<Nat> & +List<Nat> & +List<Nat> & +List<Nat>}

# =============================================================================
# S4 Laws (13-16): JSON-RPC Batch Item Cap & 25 MB Response Budget
# =============================================================================

# Law 13: A batch of more than MaxBatchCalls (1000) elements is rejected whole
# (one -32600 "batch exceeds maximum of 1000 calls" answer, nothing executed), whatever the
# response budget; a batch of at most 1000 elements is never rejected for its size.
law rpc_batch_over_1000_items_rejected_whole:
  for +xs: +List<M.RpcItem>
  for +mb: Nat
  {item_cap_ok(Nat.is_gt(M.Rpc.items_len(xs), M.Rpc.max_batch_items()), M.Rpc.serve(M.RpcCfg{M.Rpc.max_batch_items(), mb}, xs)) == True{} : Bool}

# Law 14: Every non-notification element is answered exactly once, whether or
# not the response budget is crossed (the reply is never a truncated batch).
# The elements of the model are calls, notifications and invalid requests that are
# answered on both sides of the budget. It leaves out two kinds of object for
# which that is not so: one with neither a method nor an id is answered -32600
# within the budget and skipped past it, and a reply with an id is skipped within
# it and answered -32003 past it.
law rpc_batch_answers_every_non_notification_once:
  for +xs: +List<M.RpcItem>
  for +bytes: Nat
  for +max: Nat
  {M.Ans.len(ExecOut.answers(M.Rpc.exec(xs, bytes, max))) == M.Rpc.count_answerable(xs) : Nat}

# Law 15: A batch whose reply stays within the response budget
# (including exactly AT the cap) executes and answers every element as if
# there were no budget: the cap trips only on bytes strictly above it.
law rpc_batch_within_response_cap_executes_every_element:
  for +xs: +List<M.RpcItem>
  for +bytes: Nat
  for +max: Nat
  for +within: {Nat.is_le(Pay.fold(xs, bytes), max) == True{} : Bool}
  {M.Rpc.exec(xs, bytes, max) == M.ExecOut{Rpc.all_answers(xs), Rpc.all_executes(xs)} : M.ExecOut}

# Law 16: The call whose answer would push the reply strictly over the budget has
# been executed, but its answer is replaced by -32003; every later element is
# answered -32003 as well WITHOUT being executed (later notifications get nothing).
law rpc_batch_over_response_cap_answers_rest_32003_unexecuted:
  for +id: Nat
  for +size: Nat
  for +bytes: Nat
  for +max: Nat
  for +rest: +List<M.RpcItem>
  for +over: {Nat.is_gt(Nat.add(bytes, M.Rpc.payload(M.RCall{id, size})), max) == True{} : Bool}
  {(M.Rpc.exec(Con{M.RCall{id, size}, rest}, bytes, max), Ans.all_too_large(M.Rpc.reject_rest(rest))) == (M.ExecOut{Con{M.AErr{id, M.CodeResponseTooLarge{}}, M.Rpc.reject_rest(rest)}, 1n}, True{}) : M.ExecOut & Bool}
