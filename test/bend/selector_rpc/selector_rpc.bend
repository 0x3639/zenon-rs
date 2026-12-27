import Base

# Formal Bend 2.0.40 model of Zenon Phase 7 momentum content selection and the
# JSON-RPC 2.0 batch caps:
#   - ContentSelector ordering (contract groups first, whole and in first-seen
#     order; user groups k-way merged by Dynamic Plasma price with the
#     cross-address tie broken by the LARGER hash, unlike AccountPool's
#     same-height replacement where the SMALLER hash wins),
#   - filterBlocksToCommit: atomic contract-receive + descendant batches, the
#     five consensus budgets (RLP wire bytes, protobuf content bytes, base
#     plasma, contract-block count, Dynamic Plasma price floor) and the
#     skippedAddresses height-contiguity rule,
#   - JSON-RPC batch handling: the 1000-element batch cap (whole batch answered
#     with one -32600 "batch exceeds maximum of 1000 calls" error, nothing
#     executed) and the 25_000_000-byte response budget (the answer that would
#     cross the budget is replaced by -32003 after its call has run; every later
#     element that is answered gets -32003 without being executed).
#
# Reference for the content selection (go-zenon dev
# 175f30560fa7347880f0c98cabb1ad27ba849f06):
#   - pillar/content_selector.go (sortBlocksByPriority, groupHeap,
#     filterBlocksToCommit, compareBlockPriority)
#   - dp/dp.go:234-249 (HigherPrice), chain/account_pool.go (higherPricedBlock)
# Reference for the batches (go-zenon-v1 dev 5bc3368):
#   - internal/rpc/batch.go (scanJSONArray, splitBatch, executeBatchRaw),
#     internal/rpc/types.go (MaxBatchCalls, MaxBatchResponseBytes, error codes)
# Both:
#   - zenon-rs: crates/zenon-pillar/src/content_selector.rs,
#     crates/zenon-chain/src/account_pool.rs (higher_priced_block),
#     crates/zenon-node/src/rpc/server/{handler,json,server,errors}.rs
#   - docs/ARCHITECTURE_UPGRADE_PLAN.md §8.2 (Suite #11: selector_rpc)
#
# Modelling notes:
#   - Sizes are the measured values the Go code obtains (blockWireSize,
#     contentEntrySize, blockProtoSize, the raw-field lower bound); `enc_ok`
#     is False when blockWireSize or blockProtoSize reports -1.
#   - The running budgets are derived from the committed list instead of being
#     stored: sizeEstimate == start + Σ(wire + entry), protoSizeEstimate ==
#     Σ proto, basePlasma == Σ base over user blocks, contractBlockCount ==
#     number of committed contract blocks. These are exactly the values the Go
#     loop accumulates (Nat arithmetic: no overflow; the Rust port saturates).
#   - The acknowledgement pre-filter (chain.AcknowledgementRequirement) runs
#     before ordering and is out of scope here (Suite #7 pool_recency).
#   - RPC: every element is a call, a notification or an invalid request. Left
#     out are the end of a batch whose context has ended, and two kinds of
#     object that executeBatchRaw treats differently past the budget: one with
#     neither a method nor an id (answered -32600 within it, skipped past it)
#     and a reply with an id (skipped within it, answered -32003 past it).
#   - RPC: the budget is compared after every element. executeBatchRaw does not
#     compare it after a notification, which only shows if not even the brackets
#     fit; the budget is constant and far above that.
#   - The k-way merge pops, at every step, the user group whose head is least
#     under groupHeap.Less; for the strict total order Less induces on heads
#     with non-zero base plasma, this is exactly what container/heap pops.

# =============================================================================
# S0: Blocks, Lists & Address Sets
# =============================================================================

type Blk is Data:
  Blk{
    addr: Nat,
    height: Nat,
    hash: Nat,
    contract: Bool,
    send: Bool,
    value: Nat,
    base: Nat,
    price_ok: Bool,
    lower: Nat,
    wire: Nat,
    entry: Nat,
    proto: Nat,
    enc_ok: Bool
  }

def Blk.addr(+b: Blk) -> Nat:
  match b:
    case Blk{a, _, _, _, _, _, _, _, _, _, _, _, _}:
      a

def Blk.height(+b: Blk) -> Nat:
  match b:
    case Blk{_, h, _, _, _, _, _, _, _, _, _, _, _}:
      h

def Blk.hash(+b: Blk) -> Nat:
  match b:
    case Blk{_, _, hs, _, _, _, _, _, _, _, _, _, _}:
      hs

def Blk.contract(+b: Blk) -> Bool:
  match b:
    case Blk{_, _, _, c, _, _, _, _, _, _, _, _, _}:
      c

def Blk.send(+b: Blk) -> Bool:
  match b:
    case Blk{_, _, _, _, s, _, _, _, _, _, _, _, _}:
      s

def Blk.value(+b: Blk) -> Nat:
  match b:
    case Blk{_, _, _, _, _, v, _, _, _, _, _, _, _}:
      v

def Blk.base(+b: Blk) -> Nat:
  match b:
    case Blk{_, _, _, _, _, _, bp, _, _, _, _, _, _}:
      bp

def Blks.app(+xs: +List<Blk>, +ys: +List<Blk>) -> +List<Blk>:
  match xs:
    case Nil{}:
      ys
    case Con{h, t}:
      Con{h, Blks.app(t, ys)}

def Blks.len(+xs: +List<Blk>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Blks.len(t)

# True iff no block of the list failed RLP or protobuf encoding.
def Blks.all_enc(+xs: +List<Blk>) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{Blk{_, _, _, _, _, _, _, _, _, _, _, _, e}, t}:
      Bool.and(e, Blks.all_enc(t))

# skippedAddresses: a list used as a set; membership by Nat equality.
def Addrs.mem(+x: Nat, +s: +List<Nat>) -> Bool:
  match s:
    case Nil{}:
      False{}
    case Con{h, t}:
      Bool.or(Nat.is_eq(h, x), Addrs.mem(x, t))

# `for _, dropped := range contractBatch { skippedAddresses[dropped.Address] = true }`
def Addrs.mark(+xs: +List<Blk>, +s: +List<Nat>) -> +List<Nat>:
  match xs:
    case Nil{}:
      s
    case Con{b, t}:
      Addrs.mark(t, Con{Blk.addr(b), s})

# =============================================================================
# S1: Budget Accumulators (derived from the committed list)
# =============================================================================

# sizeEstimate: start + Σ (blockWireSize + contentEntrySize).
def Wire.fold(+xs: +List<Blk>, +acc: Nat) -> Nat:
  match xs:
    case Nil{}:
      acc
    case Con{Blk{_, _, _, _, _, _, _, _, _, w, e, _, _}, t}:
      Wire.fold(t, Nat.add(acc, Nat.add(w, e)))

# protoSizeEstimate: Σ blockProtoSize.
def Proto.fold(+xs: +List<Blk>, +acc: Nat) -> Nat:
  match xs:
    case Nil{}:
      acc
    case Con{Blk{_, _, _, _, _, _, _, _, _, _, _, p, _}, t}:
      Proto.fold(t, Nat.add(acc, p))

# basePlasma: Σ BasePlasma over committed USER blocks (contract blocks never add).
def Plasma.fold(+xs: +List<Blk>, +acc: Nat) -> Nat:
  match xs:
    case Nil{}:
      acc
    case Con{Blk{_, _, _, True{}, _, _, _, _, _, _, _, _, _}, t}:
      Plasma.fold(t, acc)
    case Con{Blk{_, _, _, False{}, _, _, bp, _, _, _, _, _, _}, t}:
      Plasma.fold(t, Nat.add(acc, bp))

# contractBlockCount: number of committed contract blocks.
def CCount.fold(+xs: +List<Blk>, +acc: Nat) -> Nat:
  match xs:
    case Nil{}:
      acc
    case Con{Blk{_, _, _, True{}, _, _, _, _, _, _, _, _, _}, t}:
      CCount.fold(t, 1n+acc)
    case Con{Blk{_, _, _, False{}, _, _, _, _, _, _, _, _, _}, t}:
      CCount.fold(t, acc)

# =============================================================================
# S2: filterBlocksToCommit (content_selector.go:228-380)
# =============================================================================

type Cfg is Data:
  Cfg{
    start: Nat,
    max_wire: Nat,
    max_proto: Nat,
    max_plasma: Nat,
    max_contract: Nat
  }

# start      = worstCaseMomentumHeaderSize() + listPrefixAllowance (16)
# max_wire   = protocol.MaxDetailedMomentumWireSize
# max_proto  = verifier.MaxMomentumContentBytes
# max_plasma = plasma.Config().MaxBasePlasmaInMomentum
# max_contract = plasma.MaxContractBlocksInMomentum()

type St is Data:
  St{out: +List<Blk>, batch: +List<Blk>, skipped: +List<Nat>}

def St.out(+st: St) -> +List<Blk>:
  match st:
    case St{o, _, _}:
      o

# Contract-batch flush decision (content_selector.go:251-312), in Go order:
# block-count cap, encode failure, RLP wire budget, protobuf budget.
def Contract.decide(+cnt_over: Bool, +enc_ok: Bool, +wire_over: Bool, +proto_over: Bool) -> Bool:
  match cnt_over:
    case True{}:
      False{}
    case False{}:
      match enc_ok:
        case False{}:
          False{}
        case True{}:
          match wire_over:
            case True{}:
              False{}
            case False{}:
              Bool.not(proto_over)

def Contract.admit(+cfg: Cfg, +out: +List<Blk>, +nb: +List<Blk>) -> Bool:
  match cfg:
    case Cfg{start, mw, mp, _, mc}:
      Contract.decide(
        Nat.is_gt(Nat.add(Blks.len(nb), CCount.fold(out, 0n)), mc),
        Blks.all_enc(nb),
        Nat.is_gt(Wire.fold(nb, Wire.fold(out, start)), mw),
        Nat.is_gt(Proto.fold(nb, Proto.fold(out, 0n)), mp)
      )

# User-block admission (content_selector.go:314-376), in Go order:
# base-plasma cap, ValidPrice, wire lower bound, encode failure,
# exact RLP wire budget, protobuf budget.
def User.decide(
  +plasma_over: Bool,
  +price_ok: Bool,
  +lower_over: Bool,
  +enc_ok: Bool,
  +wire_over: Bool,
  +proto_over: Bool
) -> Bool:
  match plasma_over:
    case True{}:
      False{}
    case False{}:
      match price_ok:
        case False{}:
          False{}
        case True{}:
          match lower_over:
            case True{}:
              False{}
            case False{}:
              match enc_ok:
                case False{}:
                  False{}
                case True{}:
                  match wire_over:
                    case True{}:
                      False{}
                    case False{}:
                      Bool.not(proto_over)

def User.admit(+cfg: Cfg, +out: +List<Blk>, +b: Blk) -> Bool:
  match cfg b:
    case Cfg{start, mw, mp, mpl, _} Blk{_, _, _, _, _, _, bp, pok, lower, w, e, p, enc}:
      User.decide(
        Nat.is_gt(Nat.add(Plasma.fold(out, 0n), bp), mpl),
        pok,
        Nat.is_gt(Nat.add(Nat.add(Wire.fold(out, start), lower), e), mw),
        enc,
        Nat.is_gt(Nat.add(Wire.fold(out, start), Nat.add(w, e)), mw),
        Nat.is_gt(Nat.add(Proto.fold(out, 0n), p), mp)
      )

# Flush of a contract batch ending in a ContractReceive: commit it whole, or
# drop it whole and poison every address it holds.
def Sel.flush(+ok: Bool, +out: +List<Blk>, +batch: +List<Blk>, +b: Blk, +skipped: +List<Nat>) -> St:
  match ok:
    case True{}:
      St{Blks.app(out, Blks.app(batch, Con{b, Nil{}})), Nil{}, skipped}
    case False{}:
      St{out, Nil{}, Addrs.mark(Blks.app(batch, Con{b, Nil{}}), skipped)}

# Contract blocks accumulate while BlockType == ContractSend; only a
# ContractReceive flushes the batch (a dangling send suffix is never committed).
def Sel.contract(+s: Bool, +cfg: Cfg, +out: +List<Blk>, +batch: +List<Blk>, +skipped: +List<Nat>, +b: Blk) -> St:
  match s:
    case True{}:
      St{out, Blks.app(batch, Con{b, Nil{}}), skipped}
    case False{}:
      Sel.flush(Contract.admit(cfg, out, Blks.app(batch, Con{b, Nil{}})), out, batch, b, skipped)

# A user block is committed, or skipped AND its address poisoned (whatever
# the reason: plasma, price, lower bound, encoding, wire, protobuf).
def Sel.user(+ok: Bool, +out: +List<Blk>, +batch: +List<Blk>, +skipped: +List<Nat>, +b: Blk) -> St:
  match ok:
    case True{}:
      St{Blks.app(out, Con{b, Nil{}}), batch, skipped}
    case False{}:
      St{out, batch, Con{Blk.addr(b), skipped}}

def Sel.step.kind(+c: Bool, +cfg: Cfg, +out: +List<Blk>, +batch: +List<Blk>, +skipped: +List<Nat>, +b: Blk) -> St:
  match c:
    case True{}:
      Sel.contract(Blk.send(b), cfg, out, batch, skipped, b)
    case False{}:
      Sel.user(User.admit(cfg, out, b), out, batch, skipped, b)

# `if skippedAddresses[block.Address] { continue }` (both branches).
def Sel.step.skip(+sk: Bool, +cfg: Cfg, +out: +List<Blk>, +batch: +List<Blk>, +skipped: +List<Nat>, +b: Blk) -> St:
  match sk:
    case True{}:
      St{out, batch, skipped}
    case False{}:
      Sel.step.kind(Blk.contract(b), cfg, out, batch, skipped, b)

def Sel.step(+cfg: Cfg, +st: St, +b: Blk) -> St:
  match st:
    case St{out, batch, skipped}:
      Sel.step.skip(Addrs.mem(Blk.addr(b), skipped), cfg, out, batch, skipped, b)

def Sel.go(+xs: +List<Blk>, +cfg: Cfg, +st: St) -> St:
  match xs:
    case Nil{}:
      st
    case Con{b, t}:
      Sel.go(t, cfg, Sel.step(cfg, st, b))

# toCommit: a batch still pending at the end (dangling ContractSend) is dropped.
def Sel.filter(+cfg: Cfg, +xs: +List<Blk>) -> +List<Blk>:
  St.out(Sel.go(xs, cfg, St{Nil{}, Nil{}, Nil{}}))

# =============================================================================
# S3: Priority Comparators (cross-address > hash vs pool replacement < hash)
# =============================================================================

# dp.HigherPrice: GT = nil (a pays more per base plasma), EQ = ErrBlockPriceSame,
# LT = ErrBlockPriceWorse; aValue * b.BasePlasma vs bValue * a.BasePlasma.
def Dp.higher_price(+a: Blk, +b: Blk) -> Cmp:
  Nat.cmp(Nat.mul(Blk.value(a), Blk.base(b)), Nat.mul(Blk.value(b), Blk.base(a)))

def Sel.compare.go(+p: Cmp, +ha: Nat, +hb: Nat) -> Cmp:
  match p:
    case GT{}:
      GT{}
    case LT{}:
      LT{}
    case EQ{}:
      Nat.cmp(ha, hb)

# compareBlockPriority (content_selector.go:384-393): GT = a is emitted first.
# Exact price tie: bytes.Compare(a.Hash, b.Hash) -> the LARGER hash wins.
def Sel.compare(+a: Blk, +b: Blk) -> Cmp:
  Sel.compare.go(Dp.higher_price(a, b), Blk.hash(a), Blk.hash(b))

def Sel.prefers(+a: Blk, +b: Blk) -> Bool:
  Cmp.is_gt(Sel.compare(a, b))

def Pool.replaces.go(+p: Cmp, +ha: Nat, +hb: Nat) -> Bool:
  match p:
    case GT{}:
      True{}
    case LT{}:
      False{}
    case EQ{}:
      Nat.is_lt(ha, hb)

# AccountPool same-height replacement (higherPricedBlock / higher_priced_block):
# exact price tie -> the strictly SMALLER hash wins.
def Pool.replaces(+a: Blk, +b: Blk) -> Bool:
  Pool.replaces.go(Dp.higher_price(a, b), Blk.hash(a), Blk.hash(b))

# =============================================================================
# S4: sortBlocksByPriority (content_selector.go:140-185)
# =============================================================================

type Group is Data:
  Group{addr: Nat, contract: Bool, blocks: +List<Blk>}

def Sort.insert.go(+lt: Bool, +b: Blk, +h: Blk, +rest: +List<Blk>, +t: +List<Blk>) -> +List<Blk>:
  match lt:
    case True{}:
      Con{b, Con{h, t}}
    case False{}:
      Con{h, rest}

# Stable insertion by height (sort.SliceStable on Height <).
def Sort.insert(+b: Blk, +xs: +List<Blk>) -> +List<Blk>:
  match xs:
    case Nil{}:
      Con{b, Nil{}}
    case Con{h, t}:
      Sort.insert.go(Nat.is_lt(Blk.height(b), Blk.height(h)), b, h, Sort.insert(b, t), t)

def Sort.by_height.go(+xs: +List<Blk>, +acc: +List<Blk>) -> +List<Blk>:
  match xs:
    case Nil{}:
      acc
    case Con{h, t}:
      Sort.by_height.go(t, Sort.insert(h, acc))

def Sort.by_height(+xs: +List<Blk>) -> +List<Blk>:
  Sort.by_height.go(xs, Nil{})

def Sort.add_to.go(+same: Bool, +g: Group, +b: Blk, +rest: +List<Group>, +gs_tail: +List<Group>) -> +List<Group>:
  match same g:
    case True{} Group{a, c, bs}:
      Con{Group{a, c, Blks.app(bs, Con{b, Nil{}})}, gs_tail}
    case False{} _:
      Con{g, rest}

# Append b to its address group, creating the group (first-seen order) if new.
def Sort.add_to(+gs: +List<Group>, +b: Blk) -> +List<Group>:
  match gs:
    case Nil{}:
      Con{Group{Blk.addr(b), Blk.contract(b), Con{b, Nil{}}}, Nil{}}
    case Con{Group{a, c, bs}, t}:
      Sort.add_to.go(Nat.is_eq(a, Blk.addr(b)), Group{a, c, bs}, b, Sort.add_to(t, b), t)

def Sort.group.go(+xs: +List<Blk>, +gs: +List<Group>) -> +List<Group>:
  match xs:
    case Nil{}:
      gs
    case Con{h, t}:
      Sort.group.go(t, Sort.add_to(gs, h))

def Sort.group(+xs: +List<Blk>) -> +List<Group>:
  Sort.group.go(xs, Nil{})

# Height-sorted embedded-address groups, whole, in first-seen order.
def Sort.contract_blocks(+gs: +List<Group>) -> +List<Blk>:
  match gs:
    case Nil{}:
      Nil{}
    case Con{Group{_, True{}, bs}, t}:
      Blks.app(Sort.by_height(bs), Sort.contract_blocks(t))
    case Con{Group{_, False{}, _}, t}:
      Sort.contract_blocks(t)

type UGroup is Data:
  UGroup{order: Nat, blocks: +List<Blk>}

def Sort.user_groups(+gs: +List<Group>, +n: Nat) -> +List<UGroup>:
  match gs:
    case Nil{}:
      Nil{}
    case Con{Group{_, True{}, _}, t}:
      Sort.user_groups(t, n)
    case Con{Group{_, False{}, bs}, t}:
      Con{UGroup{n, Sort.by_height(bs)}, Sort.user_groups(t, 1n+n)}

def Sort.less.go(+c: Cmp, +oa: Nat, +ob: Nat) -> Bool:
  match c:
    case GT{}:
      True{}
    case LT{}:
      False{}
    case EQ{}:
      Nat.is_lt(oa, ob)

# groupHeap.Less: higher head priority first, then first-seen order.
def Sort.less(+a: UGroup, +b: UGroup) -> Bool:
  match a b:
    case UGroup{oa, Con{ha, _}} UGroup{ob, Con{hb, _}}:
      Sort.less.go(Sel.compare(ha, hb), oa, ob)
    case _ _:
      False{}

def Sort.pick_best.go(+lt: Bool, +g: UGroup, +best: UGroup) -> UGroup:
  match lt:
    case True{}:
      g
    case False{}:
      best

def Sort.pick_best(+gs: +List<UGroup>, +best: UGroup) -> UGroup:
  match gs:
    case Nil{}:
      best
    case Con{g, t}:
      Sort.pick_best(t, Sort.pick_best.go(Sort.less(g, best), g, best))

# Remove the head of the group with order `o`; drop the group once empty.
def Sort.advance.go(+same: Bool, +g: UGroup, +rest: +List<UGroup>, +t: +List<UGroup>) -> +List<UGroup>:
  match same g:
    case True{} UGroup{_, Nil{}}:
      t
    case True{} UGroup{_, Con{_, Nil{}}}:
      t
    case True{} UGroup{go, Con{_, Con{n, nt}}}:
      Con{UGroup{go, Con{n, nt}}, t}
    case False{} _:
      Con{g, rest}

def Sort.advance(+gs: +List<UGroup>, +o: Nat) -> +List<UGroup>:
  match gs:
    case Nil{}:
      Nil{}
    case Con{UGroup{go, bs}, t}:
      Sort.advance.go(Nat.is_eq(go, o), UGroup{go, bs}, Sort.advance(t, o), t)

type Picked is Data:
  Picked{blk: +List<Blk>, rest: +List<UGroup>}

def Sort.pick.go(+best: UGroup, +gs: +List<UGroup>) -> Picked:
  match best:
    case UGroup{o, Nil{}}:
      Picked{Nil{}, Sort.advance(gs, o)}
    case UGroup{o, Con{h, _}}:
      Picked{Con{h, Nil{}}, Sort.advance(gs, o)}

def Sort.pick(+gs: +List<UGroup>) -> Picked:
  match gs:
    case Nil{}:
      Picked{Nil{}, Nil{}}
    case Con{g, t}:
      Sort.pick.go(Sort.pick_best(t, g), Con{g, t})

def Picked.blk(+p: Picked) -> +List<Blk>:
  match p:
    case Picked{b, _}:
      b

def Picked.rest(+p: Picked) -> +List<UGroup>:
  match p:
    case Picked{_, r}:
      r

# k-way merge of user groups; `fuel` is the number of user blocks.
def Sort.merge(+fuel: Nat, +gs: +List<UGroup>) -> +List<Blk>:
  match fuel:
    case 0n:
      Nil{}
    case 1n+f:
      +p = Sort.pick(gs)
      Blks.app(Picked.blk(p), Sort.merge(f, Picked.rest(p)))

def Sort.user_count(+gs: +List<UGroup>) -> Nat:
  match gs:
    case Nil{}:
      0n
    case Con{UGroup{_, bs}, t}:
      Nat.add(Blks.len(bs), Sort.user_count(t))

def Sort.content.go(+gs: +List<Group>) -> +List<Blk>:
  +ugs = Sort.user_groups(gs, 0n)
  Blks.app(Sort.contract_blocks(gs), Sort.merge(Sort.user_count(ugs), ugs))

def Sort.content(+xs: +List<Blk>) -> +List<Blk>:
  Sort.content.go(Sort.group(xs))

# ContentSelector.Content (without the acknowledgement pre-filter).
def Sel.content(+cfg: Cfg, +xs: +List<Blk>) -> +List<Blk>:
  Sel.filter(cfg, Sort.content(xs))

# =============================================================================
# S5: JSON-RPC 2.0 Batch Item Cap & Response Byte Budget
# =============================================================================

type RpcItem is Data:
  RCall{id: Nat, size: Nat}
  RNotif{}
  RInvalidId{id: Nat, size: Nat}
  RInvalid{size: Nat}

# RCall      : a call (method + valid id); executed; its answer is `size` bytes long.
# RNotif     : a notification; executed, never answered.
# RInvalidId : not a call but with a valid id; answered -32600 in `size` bytes.
# RInvalid   : neither: not an object, or an object with an invalid id; answered -32600 with a
#              null id in `size` bytes.
#
# An object with neither a method nor an id is an RInvalid within the budget, but past it
# go-zenon-v1 (batch.go executeBatchRaw, isNotif) skips it like an RNotif. The model leaves that
# element out; the `batch_response_budget` vectors of testdata/vectors/rpc_v1_results.json pin it.

type RpcCode is Data:
  CodeResponseTooLarge{}
  CodeInvalidRequest{}

# CodeResponseTooLarge = -32003 (ErrCodeResponseTooLarge / BATCH_RESPONSE_TOO_LARGE_CODE)
# CodeInvalidRequest   = -32600 (ErrCodeInvalidRequest / INVALID_REQUEST_CODE)

type RpcAns is Data:
  AOk{id: Nat}
  AErr{id: Nat, code: RpcCode}
  ANull{code: RpcCode}

type ExecOut is Data:
  ExecOut{answers: +List<RpcAns>, executed: Nat}

type RpcOut is Data:
  RpcRejectTooLarge{}
  RpcRejectEmpty{}
  RpcReply{out: ExecOut}

type RpcCfg is Data:
  RpcCfg{max_items: Nat, max_bytes: Nat}

# MaxBatchCalls (go-zenon-v1 internal/rpc/types.go, MAX_BATCH_REQUESTS).
def Rpc.max_batch_items() -> Nat:
  1000n

# MaxBatchResponseBytes (go-zenon-v1 internal/rpc/types.go, MAX_BATCH_RESPONSE_BYTES).
def Rpc.max_batch_response_bytes() -> Nat:
  25000000n

def Rpc.default_cfg() -> RpcCfg:
  RpcCfg{Rpc.max_batch_items(), Rpc.max_batch_response_bytes()}

def Ans.app(+xs: +List<RpcAns>, +ys: +List<RpcAns>) -> +List<RpcAns>:
  match xs:
    case Nil{}:
      ys
    case Con{h, t}:
      Con{h, Ans.app(t, ys)}

def Ans.len(+xs: +List<RpcAns>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Ans.len(t)

def Rpc.items_len(+xs: +List<RpcItem>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Rpc.items_len(t)

# scanJSONArray (batch.go): before scanning each element, refuse once `left`
# (maxBatch - len(elems)) is 0. True = within the cap.
def Rpc.parse(+xs: +List<RpcItem>, +left: Nat) -> Bool:
  match xs left:
    case Nil{} _:
      True{}
    case Con{_, _} 0n:
      False{}
    case Con{_, t} 1n+k:
      Rpc.parse(t, k)

# Bytes the element's answer adds to the reply (0: no answer): the answer and the one
# character before it, the opening bracket for the first answer and a comma for the others.
def Rpc.payload(+it: RpcItem) -> Nat:
  match it:
    case RCall{_, sz}:
      1n+sz
    case RNotif{}:
      0n
    case RInvalidId{_, sz}:
      1n+sz
    case RInvalid{sz}:
      1n+sz

# The answer to an element processed within the budget.
def Rpc.answers_of(+it: RpcItem) -> +List<RpcAns>:
  match it:
    case RCall{id, _}:
      Con{AOk{id}, Nil{}}
    case RNotif{}:
      Nil{}
    case RInvalidId{id, _}:
      Con{AErr{id, CodeInvalidRequest{}}, Nil{}}
    case RInvalid{_}:
      Con{ANull{CodeInvalidRequest{}}, Nil{}}

# Number of method invocations the element causes within the budget.
def Rpc.executes(+it: RpcItem) -> Nat:
  match it:
    case RCall{_, _}:
      1n
    case RNotif{}:
      1n
    case RInvalidId{_, _}:
      0n
    case RInvalid{_}:
      0n

# 1 iff the element is answered at all (every non-notification).
def Rpc.answerable(+it: RpcItem) -> Nat:
  match it:
    case RCall{_, _}:
      1n
    case RNotif{}:
      0n
    case RInvalidId{_, _}:
      1n
    case RInvalid{_}:
      1n

def Rpc.count_answerable(+xs: +List<RpcItem>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{h, t}:
      Nat.add(Rpc.answerable(h), Rpc.count_answerable(t))

# executeBatchRaw once truncated: whatever is answered at all is answered -32003.
def Rpc.reject_rest(+xs: +List<RpcItem>) -> +List<RpcAns>:
  match xs:
    case Nil{}:
      Nil{}
    case Con{RCall{id, _}, t}:
      Con{AErr{id, CodeResponseTooLarge{}}, Rpc.reject_rest(t)}
    case Con{RNotif{}, t}:
      Rpc.reject_rest(t)
    case Con{RInvalidId{id, _}, t}:
      Con{AErr{id, CodeResponseTooLarge{}}, Rpc.reject_rest(t)}
    case Con{RInvalid{_}, t}:
      Con{ANull{CodeResponseTooLarge{}}, Rpc.reject_rest(t)}

def Rpc.exec.step(+over: Bool, +it: RpcItem, +t: +List<RpcItem>, +rest: ExecOut) -> ExecOut:
  match over:
    case True{}:
      ExecOut{Rpc.reject_rest(Con{it, t}), Rpc.executes(it)}
    case False{}:
      match rest:
        case ExecOut{ans, n}:
          ExecOut{Ans.app(Rpc.answers_of(it), ans), Nat.add(Rpc.executes(it), n)}

# executeBatchRaw's loop: process the element and account its answer. The first answer that
# would take the reply strictly over the budget is dropped, and its element and all later ones
# are answered per reject_rest.
def Rpc.exec(+xs: +List<RpcItem>, +bytes: Nat, +max: Nat) -> ExecOut:
  match xs:
    case Nil{}:
      ExecOut{Nil{}, 0n}
    case Con{it, t}:
      +nb = Nat.add(bytes, Rpc.payload(it))
      Rpc.exec.step(Nat.is_gt(nb, max), it, t, Rpc.exec(t, nb, max))

def Rpc.batch(+xs: +List<RpcItem>, +max: Nat) -> RpcOut:
  match xs:
    case Nil{}:
      RpcRejectEmpty{}
    case Con{h, t}:
      # 1n: the closing bracket.
      RpcReply{Rpc.exec(Con{h, t}, 1n, max)}

def Rpc.serve.go(+ok: Bool, +max: Nat, +xs: +List<RpcItem>) -> RpcOut:
  match ok:
    case False{}:
      RpcRejectTooLarge{}
    case True{}:
      Rpc.batch(xs, max)

# HandlePayload on an array: splitBatch (item cap, empty batch), then executeBatchRaw.
def Rpc.serve(+cfg: RpcCfg, +xs: +List<RpcItem>) -> RpcOut:
  match cfg:
    case RpcCfg{mi, mb}:
      Rpc.serve.go(Rpc.parse(xs, mi), mb, xs)
