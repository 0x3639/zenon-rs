//! Deterministic shrinking property tests (`zenon-testkit`) for `zenon-nom` (`L2`).
//!
//! Covers every Phase-0 `zenon-nom` `INCLUDE` row in `docs/BUG_CATALOG.md`
//! (`RS-22`, `#213`, `#237`, `#240`, `#363`, `#468`, `#607`, `#672`) plus wire/hash/signature
//! invariants and 2 MiB stack-safety at `MAX_DESCENDANT_DEPTH` (`10_000`).

use zenon_common::math::{WireInt, U256};
use zenon_common::protowire::{decode_tag, skip_field_iterative};
use zenon_common::types::{
    AccountHeader, AccountHeaderProto, Address, AddressProto, Hash, HashHeight, HashHeightProto,
    HashProto, ZenonTokenStandard,
};
use zenon_nom::{
    de_proto_account_block, de_proto_momentum, de_proto_momentum_content, de_serialize_nonce,
    AccountBlock, AccountBlockMarshal, AccountBlockProto, DescendantBlockMarshals,
    DescendantBlocks, DetailedMomentum, Momentum, MomentumContent, MomentumProto, NomError, Nonce,
    DYNAMIC_PLASMA_MOMENTUM_VERSION, MAX_AMOUNT_DIGITS, MAX_DESCENDANT_DEPTH,
};
use zenon_testkit::{
    check_prop, check_prop_with, prop_assert, prop_assert_eq, prop_assert_ne, Gen, PropConfig,
};

const EMPTY_SHA3_HEX: &str = "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a";

// ---------------------------------------------------------------------------
// Deterministic shrinkable generators for `zenon-nom` domain & wire types
// ---------------------------------------------------------------------------

fn gen_hash(g: &mut Gen<'_>) -> Hash {
    Hash::from(g.fixed_bytes::<32>())
}

fn gen_address(g: &mut Gen<'_>) -> Address {
    Address::from(g.fixed_bytes::<20>())
}

fn gen_zts(g: &mut Gen<'_>) -> ZenonTokenStandard {
    ZenonTokenStandard::from_bytes(&g.fixed_bytes::<10>()).unwrap()
}

fn flip_hash(h: Hash) -> Hash {
    let mut raw = *h.as_bytes();
    raw[0] ^= 1;
    Hash::from(raw)
}

fn flip_address(a: Address) -> Address {
    let mut raw = *a.as_bytes();
    raw[0] ^= 1;
    Address::from(raw)
}

fn flip_zts(z: ZenonTokenStandard) -> ZenonTokenStandard {
    let mut raw = *z.as_bytes();
    raw[0] ^= 1;
    ZenonTokenStandard::from_bytes(&raw).unwrap()
}

fn gen_hash_height(g: &mut Gen<'_>) -> HashHeight {
    HashHeight {
        hash: gen_hash(g),
        height: g.boundary_u64(),
    }
}

fn gen_nonce(g: &mut Gen<'_>) -> Nonce {
    Nonce::new(g.fixed_bytes::<8>())
}

fn gen_wire_int(g: &mut Gen<'_>, allow_negative: bool) -> WireInt {
    g.span(|g| {
        let neg = allow_negative && g.bool();
        match g.range_usize(0..=4) {
            0 => WireInt::ZERO,
            1 => {
                let v = g.boundary_u64();
                if v == 0 {
                    WireInt::ZERO
                } else {
                    WireInt::Inline {
                        neg,
                        mag: U256::from_u64(v),
                    }
                }
            }
            2 => {
                let limbs = [g.u64(), g.u64(), g.u64(), g.u64()];
                let mag = U256::from_limbs(limbs);
                if mag.is_zero() {
                    WireInt::ZERO
                } else {
                    WireInt::Inline { neg, mag }
                }
            }
            3 => WireInt::Inline {
                neg,
                mag: U256::MAX,
            },
            _ => {
                // Oversized >= 2^256 (33..=40 bytes, non-zero MSB).
                let extra = g.range_usize(1..=8);
                let mut be = vec![0u8; 32 + extra];
                be[0] = g.range_u64(1..=255) as u8;
                for slot in &mut be[1..] {
                    *slot = g.u8();
                }
                WireInt::from_be_signed_mag(neg, &be)
            }
        }
    })
}

fn gen_account_block(g: &mut Gen<'_>, max_depth: usize, allow_negative: bool) -> AccountBlock {
    g.span(|g| {
        let desc = if max_depth == 0 {
            Vec::new()
        } else {
            g.vec_of(0..=2, |g| {
                gen_account_block(g, max_depth - 1, allow_negative)
            })
        };
        let mut ab = AccountBlock {
            version: g.range_u64(0..=2),
            chain_identifier: g.boundary_u64(),
            block_type: g.range_u64(1..=5),
            hash: Hash::ZERO,
            previous_hash: gen_hash(g),
            height: g.boundary_u64(),
            momentum_acknowledged: gen_hash_height(g),
            address: gen_address(g),
            to_address: gen_address(g),
            amount: gen_wire_int(g, allow_negative),
            token_standard: gen_zts(g),
            from_block_hash: gen_hash(g),
            descendant_blocks: DescendantBlocks(desc),
            data: g.bytes(0..=48),
            fused_plasma: g.boundary_u64(),
            difficulty: g.boundary_u64(),
            nonce: gen_nonce(g),
            base_plasma: g.boundary_u64(),
            total_plasma: g.boundary_u64(),
            changes_hash: gen_hash(g),
            public_key: if g.bool() {
                g.fixed_bytes::<32>().to_vec()
            } else {
                Vec::new()
            },
            signature: if g.bool() {
                g.bytes(0..=64)
            } else {
                Vec::new()
            },
        };
        ab.hash = ab.compute_hash();
        ab
    })
}

fn gen_account_header(g: &mut Gen<'_>) -> AccountHeader {
    AccountHeader {
        address: gen_address(g),
        hash_height: gen_hash_height(g),
    }
}

fn gen_momentum(g: &mut Gen<'_>) -> Momentum {
    g.span(|g| {
        let version = *g.one_of(&[1u64, 2u64]);
        let content = MomentumContent(g.vec_of(0..=4, gen_account_header));
        let mut m = Momentum {
            version,
            chain_identifier: g.boundary_u64(),
            hash: Hash::ZERO,
            previous_hash: gen_hash(g),
            height: g.boundary_u64(),
            timestamp_unix: g.boundary_u64(),
            timestamp: None,
            data: g.bytes(0..=32),
            content,
            changes_hash: gen_hash(g),
            public_key: if g.bool() {
                g.fixed_bytes::<32>().to_vec()
            } else {
                Vec::new()
            },
            signature: if g.bool() {
                g.bytes(0..=64)
            } else {
                Vec::new()
            },
            next_fusion_price: if g.bool() { g.boundary_u64() } else { 0 },
            next_work_price: if g.bool() { g.boundary_u64() } else { 0 },
        };
        m.hash = m.compute_hash();
        m
    })
}

fn gen_marshal_with_nulls(g: &mut Gen<'_>, max_depth: usize) -> AccountBlockMarshal {
    g.span(|g| {
        let mut m = gen_account_block(g, 0, true).to_nom_marshal_json();
        if max_depth > 0 {
            let children = g.vec_of(0..=3, |g| {
                if g.bool() {
                    Some(gen_marshal_with_nulls(g, max_depth - 1))
                } else {
                    None
                }
            });
            m.descendant_blocks = DescendantBlockMarshals(children);
        }
        m
    })
}

/// The same tree with every amount above 256 bits cut to its first 32 bytes.
fn with_amounts_cut_to_256_bits(block: &AccountBlock) -> AccountBlock {
    let descendants: Vec<_> = block
        .descendant_blocks
        .iter()
        .map(with_amounts_cut_to_256_bits)
        .collect();
    AccountBlock {
        amount: match &block.amount {
            WireInt::Oversized { mag_be, .. } => WireInt::from_be_unsigned(&mag_be[..32]),
            amount => amount.clone(),
        },
        descendant_blocks: descendants.into(),
        ..block.clone()
    }
}

fn all_amounts_within_json_limit(root: &AccountBlock) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.amount.to_dec_string().len() > MAX_AMOUNT_DIGITS {
            return false;
        }
        for child in &node.descendant_blocks {
            stack.push(child);
        }
    }
    true
}

fn without_plasma(block: &AccountBlock) -> AccountBlock {
    let descendants: Vec<_> = block.descendant_blocks.iter().map(without_plasma).collect();
    AccountBlock {
        base_plasma: 0,
        total_plasma: 0,
        descendant_blocks: descendants.into(),
        ..block.clone()
    }
}

fn build_deep_block_chain(depth: usize) -> AccountBlock {
    let mut cur = AccountBlock {
        height: depth as u64,
        ..Default::default()
    };
    for h in (0..depth).rev() {
        let mut parent = AccountBlock {
            height: h as u64,
            ..Default::default()
        };
        parent.descendant_blocks.push(cur);
        cur = parent;
    }
    cur
}

// ---------------------------------------------------------------------------
// 1. RS-22 (Trap T8): Wire codecs (RLP/Proto/JSON, encoded_len, tag 16, 10k depth)
// ---------------------------------------------------------------------------

#[test]
fn prop_wire_codecs_iterative_10k_tag16_fixed32_nested_rlp_and_leu64_keys() {
    check_prop_with(
        "rs22_nom_wire_codecs_roundtrip_and_lengths",
        PropConfig::default().cases(128),
        |g| {
            // 1. Nonce [[8B]] nested RLP list framing + text roundtrip.
            let nonce = gen_nonce(g);
            let n_rlp = nonce.encode_rlp();
            prop_assert_eq!(n_rlp.len(), nonce.rlp_encoded_len());
            prop_assert_eq!(n_rlp.len(), 10);
            prop_assert_eq!(n_rlp[0], 0xc9);
            prop_assert_eq!(n_rlp[1], 0x88);
            prop_assert_eq!(Nonce::decode_rlp(&n_rlp).unwrap(), nonce);
            prop_assert_eq!(Nonce::from_hex(&nonce.marshal_text()).unwrap(), nonce);

            // 2. AccountBlock Protobuf (tag 16 skipped, direct == to_proto, exact encoded_len),
            //    RLP (exact rlp_encoded_len, negative rejection), and JSON (iterative == serde).
            //    An amount above 256 bits has no wire form, as in go-zenon-v1.
            let wide = gen_account_block(g, 2, false);
            let ab = with_amounts_cut_to_256_bits(&wide);
            if wide != ab {
                let dm = DetailedMomentum::new(Momentum::default(), vec![wide.copy()]);
                for err in [
                    wide.serialize().err(),
                    wide.encode_rlp().err(),
                    wide.try_rlp_length().err(),
                    dm.encode_rlp().err(),
                ] {
                    prop_assert_eq!(err, Some(NomError::AmountBytesTooLong));
                }
            }
            let pb_bytes = ab.serialize().unwrap();
            prop_assert_eq!(pb_bytes.len(), ab.proto_encoded_len());
            let pb = ab.to_proto();
            prop_assert_eq!(pb.encoded_len(), ab.proto_encoded_len());
            prop_assert_eq!(pb.encode_to_vec(), pb_bytes);
            prop_assert_eq!(AccountBlock::deserialize(&pb_bytes).unwrap(), ab);

            // The length without plasma is that of the same tree with every plasma field zero.
            let no_plasma = without_plasma(&ab);
            prop_assert_eq!(
                ab.proto_encoded_len_without_plasma(),
                no_plasma.serialize().unwrap().len()
            );
            prop_assert_eq!(
                no_plasma.proto_encoded_len_without_plasma(),
                no_plasma.proto_encoded_len()
            );

            // Walk top-level protobuf tags: tag 16 MUST NEVER appear; tag 17 appears iff difficulty != 0.
            let mut cursor = pb_bytes.as_slice();
            let mut saw_tag_17 = false;
            while !cursor.is_empty() {
                let (tag, wt) = decode_tag(&mut cursor).map_err(|e| e.to_string())?;
                prop_assert_ne!(
                    tag,
                    16,
                    "tag 16 must remain skipped in AccountBlock wire bytes"
                );
                if tag == 17 {
                    saw_tag_17 = true;
                }
                skip_field_iterative(wt, tag, &mut cursor).map_err(|e| e.to_string())?;
            }
            prop_assert_eq!(saw_tag_17, ab.difficulty != 0);

            let rlp_bytes = ab.encode_rlp().unwrap();
            prop_assert_eq!(rlp_bytes.len(), ab.rlp_encoded_len());
            prop_assert_eq!(ab.try_rlp_length().unwrap(), rlp_bytes.len());
            prop_assert_eq!(AccountBlock::decode_rlp(&rlp_bytes).unwrap(), ab);

            let json_iter = wide.marshal_json().map_err(|e| e.to_string())?;
            let json_serde = serde_json::to_vec(&wide).map_err(|e| e.to_string())?;
            prop_assert_eq!(json_iter, json_serde);
            if all_amounts_within_json_limit(&wide) {
                prop_assert_eq!(
                    AccountBlock::unmarshal_json(&json_iter).map_err(|e| e.to_string())?,
                    wide
                );
                prop_assert_eq!(
                    serde_json::from_slice::<AccountBlock>(&json_iter).map_err(|e| e.to_string())?,
                    wide
                );
            } else {
                // U256::MAX (78 digits) and Oversized >= 2^256 MUST fail JSON decode with AmountTooLong (#240).
                let err = AccountBlock::unmarshal_json(&json_iter).unwrap_err();
                let leaf = err.as_descendant_error().map_or(&err, |d| d.unwrap_inner());
                prop_assert!(
                    matches!(
                        leaf,
                        NomError::AmountTooLong {
                            max: MAX_AMOUNT_DIGITS,
                            ..
                        }
                    ),
                    "expected AmountTooLong, got {err:?}"
                );
                prop_assert!(serde_json::from_slice::<AccountBlock>(&json_iter).is_err());
            }

            // go-zenon-v1 has no negative amount: no encoder writes one and JSON refuses it.
            let mut neg_ab = ab.copy();
            neg_ab.amount = WireInt::from_i64(-1 - (g.u32() as i64));
            prop_assert_eq!(neg_ab.serialize().unwrap_err(), NomError::NegativeAmount);
            prop_assert_eq!(neg_ab.encode_rlp().unwrap_err(), NomError::NegativeAmount);
            prop_assert_eq!(
                neg_ab.try_rlp_length().unwrap_err(),
                NomError::NegativeAmount
            );
            if all_amounts_within_json_limit(&neg_ab) {
                let neg_json = neg_ab.marshal_json().map_err(|e| e.to_string())?;
                prop_assert_eq!(
                    AccountBlock::unmarshal_json(&neg_json).unwrap_err(),
                    NomError::NegativeAmount
                );
            }

            // 3. Momentum & DetailedMomentum Protobuf / RLP / JSON roundtrip + exact encoded lengths.
            let m = gen_momentum(g);
            let m_pb = m.serialize().map_err(|e| e.to_string())?;
            prop_assert_eq!(m_pb.len(), m.proto_encoded_len());
            prop_assert_eq!(m.to_proto().encode_to_vec(), m_pb);
            prop_assert_eq!(Momentum::deserialize(&m_pb).map_err(|e| e.to_string())?, m);

            let m_rlp = m.encode_rlp();
            prop_assert_eq!(m_rlp.len(), m.rlp_encoded_len());
            prop_assert_eq!(Momentum::decode_rlp(&m_rlp).map_err(|e| e.to_string())?, m);

            let m_json = m.marshal_json().map_err(|e| e.to_string())?;
            prop_assert_eq!(
                Momentum::unmarshal_json(&m_json).map_err(|e| e.to_string())?,
                m
            );
            prop_assert_eq!(
                serde_json::from_slice::<Momentum>(&m_json).map_err(|e| e.to_string())?,
                m
            );

            let dm = DetailedMomentum::new(m.clone(), vec![ab]);
            let dm_rlp = dm.encode_rlp().map_err(|e| e.to_string())?;
            prop_assert_eq!(dm_rlp.len(), dm.rlp_encoded_len());
            prop_assert_eq!(
                DetailedMomentum::decode_rlp(&dm_rlp).map_err(|e| e.to_string())?,
                dm
            );
            let dm_json_ok = all_amounts_within_json_limit(&wide);
            let dm = DetailedMomentum::new(m, vec![wide]);
            let dm_json = dm.marshal_json().map_err(|e| e.to_string())?;
            if dm_json_ok {
                prop_assert_eq!(
                    DetailedMomentum::unmarshal_json(&dm_json).map_err(|e| e.to_string())?,
                    dm
                );
                prop_assert_eq!(
                    serde_json::from_slice::<DetailedMomentum>(&dm_json)
                        .map_err(|e| e.to_string())?,
                    dm
                );
            } else {
                prop_assert!(DetailedMomentum::unmarshal_json(&dm_json).is_err());
            }
            Ok(())
        },
    );

    // Explicit 2 MiB thread stack test verifying > 1,000 nesting and exact 10,000 boundary.
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let deep_1200 = build_deep_block_chain(1_200);
            let pb = deep_1200.serialize().unwrap();
            assert_eq!(pb.len(), deep_1200.proto_encoded_len());
            assert_eq!(AccountBlock::deserialize(&pb).unwrap(), deep_1200);

            let rlp = deep_1200.encode_rlp().unwrap();
            assert_eq!(rlp.len(), deep_1200.rlp_encoded_len());
            assert_eq!(AccountBlock::decode_rlp(&rlp).unwrap(), deep_1200);

            let js = deep_1200.marshal_json().unwrap();
            assert_eq!(AccountBlock::unmarshal_json(&js).unwrap(), deep_1200);

            let over_limit = build_deep_block_chain(MAX_DESCENDANT_DEPTH + 1);
            assert_eq!(
                over_limit.encode_rlp().unwrap_err(),
                NomError::DescendantDepthExceeded {
                    max: MAX_DESCENDANT_DEPTH
                }
            );
            let cloned = over_limit.copy();
            assert_eq!(cloned, over_limit);
            drop(cloned);
            drop(over_limit);
        })
        .expect("spawn 2 MiB thread")
        .join()
        .expect("2 MiB deep-nesting thread panicked");
}

// ---------------------------------------------------------------------------
// 2. #213 (7af48291): Keep nil descendant entries across wire marshal/unmarshal
// ---------------------------------------------------------------------------

/// The first thing a reader of the block's JSON has to refuse: `amount` comes before
/// `descendantBlocks`.
fn first_json_error(block: &AccountBlockMarshal) -> Option<NomError> {
    let digits = block.amount.trim_start_matches('-');
    if digits.len() > MAX_AMOUNT_DIGITS {
        return Some(NomError::AmountTooLong {
            len: digits.len(),
            max: MAX_AMOUNT_DIGITS,
        });
    }
    if digits != block.amount {
        return Some(NomError::NegativeAmount);
    }
    let mut entries = block.descendant_blocks.iter().enumerate();
    entries.find_map(|(index, entry)| match entry {
        None => Some(NomError::NullDescendant { index }),
        Some(child) => first_json_error(child),
    })
}

#[test]
fn prop_keep_a_nil_descendant_entry_7af482() {
    check_prop("bug213_keep_nil_descendant_entry", |g| {
        let mut m = gen_marshal_with_nulls(g, 2);
        // Guarantee at least one None slot exists in the root's descendants so every case exercises #213.
        let insert_pos = g.range_usize(0..=m.descendant_blocks.len());
        m.descendant_blocks.insert(insert_pos, None);

        let wire = m.marshal_json().unwrap();
        let serde_wire = serde_json::to_vec(&m).unwrap();
        prop_assert_eq!(wire, serde_wire);

        // The null is written, and refused where it is read, as in go-zenon-v1.
        let err = AccountBlockMarshal::unmarshal_json(&wire).unwrap_err();
        prop_assert_eq!(err, first_json_error(&m).unwrap());
        let serde_err = serde_json::from_slice::<AccountBlockMarshal>(&wire).unwrap_err();
        prop_assert!(serde_err.to_string().starts_with(&err.to_string()));

        // Conversion to AccountBlock drops None entries while keeping all Some entries in order.
        let expected_some_count = m.descendant_blocks.iter().filter(|x| x.is_some()).count();
        let ab = m.from_nom_marshal_json();
        prop_assert_eq!(ab.descendant_blocks.len(), expected_some_count);
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// 3. #237 (613c16b2): Locate deep decode failures ONCE with compact elided Display
// ---------------------------------------------------------------------------

#[test]
fn prop_locate_a_deep_decode_failure_613c16() {
    check_prop_with(
        "bug237_locate_deep_failure_once",
        PropConfig::default().cases(128),
        |g| {
            let depth = g.range_usize(1..=16);
            let mut path = Vec::with_capacity(depth);
            for _ in 0..depth {
                path.push(g.range_usize(0..=2));
            }

            // Build an AccountBlockMarshal tree whose unique failing node sits at `path`.
            let fail_kind = g.range_usize(0..=2);
            let mut leaf = AccountBlock::default().to_nom_marshal_json();
            match fail_kind {
                0 => leaf.amount = "9".repeat(MAX_AMOUNT_DIGITS + 1),
                1 => leaf.nonce = "dead".into(), // wrong nonce length
                _ => {
                    leaf.descendant_blocks.push(None);
                }
            }
            let mut cur = leaf;
            for &idx in path.iter().rev() {
                let mut parent = AccountBlock::default().to_nom_marshal_json();
                for _ in 0..idx {
                    parent
                        .descendant_blocks
                        .push(Some(AccountBlock::default().to_nom_marshal_json()));
                }
                parent.descendant_blocks.push(Some(cur));
                cur = parent;
            }

            let err = cur.check().unwrap_err();
            let de = err
                .as_descendant_error()
                .ok_or_else(|| format!("expected DescendantError, got {err:?}"))?;
            prop_assert_eq!(de.path, path);
            prop_assert!(
                de.unwrap_inner().as_descendant_error().is_none(),
                "error must be located ONCE, not nested inside another DescendantError"
            );
            let rendered = err.to_string();
            prop_assert!(
                rendered.len() <= 1024,
                "elided display exceeded 1024 bytes: {}",
                rendered.len()
            );

            // Also verify de_proto_account_block locates a deep proto error ONCE.
            let mut bad_leaf = AccountBlock::default().to_proto();
            bad_leaf.nonce = vec![1, 2, 3]; // invalid 3-byte nonce
            let mut cur_pb = bad_leaf;
            for &idx in path.iter().rev() {
                let mut parent = AccountBlock::default().to_proto();
                for _ in 0..idx {
                    parent
                        .descendant_blocks
                        .push(AccountBlock::default().to_proto());
                }
                parent.descendant_blocks.push(cur_pb);
                cur_pb = parent;
            }
            match de_proto_account_block(Some(&cur_pb)).unwrap_err() {
                NomError::InvalidDescendantPath {
                    path: got_path,
                    source,
                } => {
                    prop_assert_eq!(got_path, path);
                    prop_assert!(!matches!(*source, NomError::InvalidDescendantPath { .. }));
                    prop_assert!(format!("{source}").len() <= 256);
                }
                other => return Err(format!("expected InvalidDescendantPath, got {other:?}")),
            }
            Ok(())
        },
    );

    // Deep path (1,500 levels) on 2 MiB stack: elided Display stays compact (<= 1024B).
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let mut cur = AccountBlock::default().to_nom_marshal_json();
            cur.amount = "9".repeat(MAX_AMOUNT_DIGITS + 1);
            for _ in 0..1_500 {
                let mut p = AccountBlock::default().to_nom_marshal_json();
                p.descendant_blocks.push(Some(cur));
                cur = p;
            }
            let err = cur.check().unwrap_err();
            let de = err.as_descendant_error().expect("DescendantError");
            assert_eq!(de.path.len(), 1_500);
            let msg = err.to_string();
            assert!(msg.contains("1495 more levels"), "unexpected msg: {msg}");
            assert!(msg.len() <= 512, "message too long: {}", msg.len());
        })
        .expect("spawn 2 MiB thread")
        .join()
        .expect("deep path error thread panicked");
}

// ---------------------------------------------------------------------------
// 4. #240 (52cda4ef): One-pass JSON decode & MAX_AMOUNT_DIGITS (77) bound
// ---------------------------------------------------------------------------

#[test]
fn prop_decode_account_block_json_in_52cda4() {
    check_prop("bug240_amount_length_bound_and_signs", |g| {
        let sign = *g.one_of(&["", "-", "+"]);
        let digit_len = g.range_usize(1..=96);
        let mut digits = String::with_capacity(sign.len() + digit_len);
        digits.push_str(sign);
        // Non-zero leading digit so magnitude matches exact digit count.
        digits.push((b'1' + g.range_u64(0..=8) as u8) as char);
        for _ in 1..digit_len {
            digits.push((b'0' + g.range_u64(0..=9) as u8) as char);
        }

        let json = format!(r#"{{"amount":"{digits}","nonce":"0000000000000000"}}"#);
        let res_iter = AccountBlock::unmarshal_json(json.as_bytes());
        let res_serde = serde_json::from_str::<AccountBlock>(&json);

        // A leading '+' counts toward the limit, a leading '-' does not (go-zenon-v1 `ParseDecimal`).
        let counted = digits.strip_prefix('-').unwrap_or(&digits).len();
        if counted > MAX_AMOUNT_DIGITS {
            prop_assert_eq!(
                res_iter.unwrap_err(),
                NomError::AmountTooLong {
                    len: counted,
                    max: MAX_AMOUNT_DIGITS
                }
            );
            prop_assert!(res_serde.is_err());
        } else if sign == "-" {
            prop_assert_eq!(res_iter.unwrap_err(), NomError::NegativeAmount);
            prop_assert!(res_serde.is_err());
        } else {
            let ab = res_iter.unwrap();
            let ab_serde = res_serde.unwrap();
            prop_assert_eq!(ab, ab_serde);
            // Leading '+' is normalized away.
            let expected = digits.strip_prefix('+').unwrap_or(&digits);
            prop_assert_eq!(ab.amount.to_dec_string(), expected);
        }
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// 5. #363 (e47b45a3): Reject null descendant & null DetailedMomentum entries
// ---------------------------------------------------------------------------

#[test]
fn prop_chain_nom_rpc_api_reject_e47b45() {
    check_prop("bug363_reject_null_descendant_and_dm_entries", |g| {
        // Root-level null descendant at arbitrary index.
        let prefix_len = g.range_usize(0..=3);
        let suffix_len = g.range_usize(0..=2);
        let mut m = AccountBlock::default().to_nom_marshal_json();
        for _ in 0..prefix_len {
            m.descendant_blocks
                .push(Some(AccountBlock::default().to_nom_marshal_json()));
        }
        m.descendant_blocks.push(None);
        for _ in 0..suffix_len {
            m.descendant_blocks
                .push(Some(AccountBlock::default().to_nom_marshal_json()));
        }
        let wire = m.marshal_json().unwrap();
        prop_assert_eq!(
            AccountBlock::unmarshal_json(&wire).unwrap_err(),
            NomError::NullDescendant { index: prefix_len }
        );
        let serde_err = serde_json::from_slice::<AccountBlock>(&wire)
            .unwrap_err()
            .to_string();
        prop_assert!(serde_err.contains(&format!("descendant block at index {prefix_len} is null")));

        // DetailedMomentum with null entry in blocks at arbitrary index.
        let dm_prefix = g.range_usize(0..=3);
        let mut items = vec![r#"{"nonce":"0000000000000000"}"#; dm_prefix];
        items.push("null");
        let dm_json = format!(r#"{{"momentum":{{}},"blocks":[{}]}}"#, items.join(","));
        let dm_err = DetailedMomentum::unmarshal_json(dm_json.as_bytes())
            .unwrap_err()
            .to_string();
        prop_assert!(dm_err.contains(&format!("account block at index {dm_prefix} is null")));
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// 6. #468 (07223648): DeProto helpers & wire decoders return Err, never panic
// ---------------------------------------------------------------------------

#[test]
fn prop_return_errors_from_deproto_helpers_072236() {
    check_prop("bug468_deproto_and_wire_decoders_never_panic", |g| {
        // 1. Corrupt a single required AccountBlockProto field (wrong length or None) -> Err.
        let mut pb = gen_account_block(g, 0, false).to_proto();
        let bad_len = *g.one_of(&[0usize, 1, 7, 9, 19, 21, 31, 33]);
        let bad_bytes = vec![0xab; bad_len];
        match g.range_usize(0..=9) {
            0 => {
                pb.hash = if g.bool() {
                    None
                } else {
                    Some(HashProto { hash: bad_bytes })
                }
            }
            1 => {
                pb.previous_hash = if g.bool() {
                    None
                } else {
                    Some(HashProto { hash: bad_bytes })
                }
            }
            2 => {
                pb.momentum_acknowledged = if g.bool() {
                    None
                } else {
                    Some(HashHeightProto {
                        hash: if g.bool() {
                            None
                        } else {
                            Some(HashProto { hash: bad_bytes })
                        },
                        height: 1,
                    })
                }
            }
            3 => {
                pb.address = if g.bool() {
                    None
                } else {
                    Some(AddressProto { address: bad_bytes })
                }
            }
            4 => {
                pb.to_address = if g.bool() {
                    None
                } else {
                    Some(AddressProto { address: bad_bytes })
                }
            }
            5 => pb.token_standard = bad_bytes,
            6 => {
                pb.from_block_hash = if g.bool() {
                    None
                } else {
                    Some(HashProto { hash: bad_bytes })
                }
            }
            7 => pb.nonce = bad_bytes,
            8 => {
                pb.changes_hash = if g.bool() {
                    None
                } else {
                    Some(HashProto { hash: bad_bytes })
                }
            }
            _ => {
                // MomentumProto malformed content or nil hash.
                let mut mp = gen_momentum(g).to_proto();
                if g.bool() {
                    mp.hash = None;
                } else {
                    mp.content.push(AccountHeaderProto {
                        address: Some(AddressProto { address: bad_bytes }),
                        hash_height: None,
                    });
                }
                prop_assert!(de_proto_momentum(Some(&mp)).is_err());
                prop_assert!(de_proto_momentum(None).is_err());
                prop_assert!(de_proto_account_block(None).is_err());
                return Ok(());
            }
        }
        // Only assert error when the chosen bad_len actually mismatches that field's required width.
        let res = de_proto_account_block(Some(&pb));
        let mut expected_err = true;
        if pb.nonce.len() == 8
            && pb.token_standard.len() == 10
            && pb.hash.as_ref().is_some_and(|h| h.hash.len() == 32)
            && pb
                .previous_hash
                .as_ref()
                .is_some_and(|h| h.hash.len() == 32)
            && pb
                .from_block_hash
                .as_ref()
                .is_some_and(|h| h.hash.len() == 32)
            && pb.changes_hash.as_ref().is_some_and(|h| h.hash.len() == 32)
            && pb.address.as_ref().is_some_and(|a| a.address.len() == 20)
            && pb
                .to_address
                .as_ref()
                .is_some_and(|a| a.address.len() == 20)
            && pb
                .momentum_acknowledged
                .as_ref()
                .and_then(|hh| hh.hash.as_ref())
                .is_some_and(|h| h.hash.len() == 32)
        {
            expected_err = false;
        }
        prop_assert_eq!(res.is_err(), expected_err);

        // 2. Arbitrary raw bytes across every wire decoder MUST NOT panic.
        let raw = g.bytes(0..=96);
        let _ = AccountBlock::deserialize(&raw);
        let _ = Momentum::deserialize(&raw);
        let _ = AccountBlockProto::decode(&raw);
        let _ = MomentumProto::decode(&raw);
        let _ = AccountBlock::decode_rlp(&raw);
        let _ = Momentum::decode_rlp(&raw);
        let _ = DetailedMomentum::decode_rlp(&raw);
        let _ = Nonce::decode_rlp(&raw);
        let _ = AccountBlock::unmarshal_json(&raw);
        let _ = AccountBlockMarshal::unmarshal_json(&raw);
        let _ = Momentum::unmarshal_json(&raw);
        let _ = DetailedMomentum::unmarshal_json(&raw);
        let _ = de_serialize_nonce(&raw);
        let _ = de_proto_momentum_content(&[AccountHeaderProto {
            address: Some(AddressProto {
                address: raw.clone(),
            }),
            hash_height: None,
        }]);
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// 7. #607 (00fc7559): equal_bytes detects any field delta + v1/v2 & hash laws
// ---------------------------------------------------------------------------

#[test]
fn prop_chain_protocol_replace_pool_copy_00fc75() {
    check_prop("bug607_equal_bytes_and_consensus_hash_laws", |g| {
        let a = gen_account_block(g, 1, false);
        let mut b = a.copy();
        prop_assert!(a.equal_bytes(&b));

        // Mutate one chosen field on `b`; equal_bytes MUST return false.
        match g.range_usize(0..=20) {
            0 => b.version = b.version.wrapping_add(1),
            1 => b.chain_identifier = b.chain_identifier.wrapping_add(1),
            2 => b.block_type = b.block_type.wrapping_add(1),
            3 => b.hash = flip_hash(b.hash),
            4 => b.previous_hash = flip_hash(b.previous_hash),
            5 => b.height = b.height.wrapping_add(1),
            6 => b.momentum_acknowledged.height = b.momentum_acknowledged.height.wrapping_add(1),
            7 => b.address = flip_address(b.address),
            8 => b.to_address = flip_address(b.to_address),
            9 => {
                // Change magnitude so Protobuf BigIntToBytes differs.
                b.amount = if b.amount.is_zero() {
                    WireInt::from_u64(1)
                } else {
                    WireInt::ZERO
                };
            }
            10 => b.token_standard = flip_zts(b.token_standard),
            11 => b.from_block_hash = flip_hash(b.from_block_hash),
            12 => b.descendant_blocks.push(AccountBlock::default()),
            13 => b.data.push(0x42),
            14 => b.fused_plasma = b.fused_plasma.wrapping_add(1),
            15 => b.difficulty = b.difficulty.wrapping_add(1),
            16 => b.nonce.data[0] ^= 1,
            17 => b.base_plasma = b.base_plasma.wrapping_add(1),
            18 => b.total_plasma = b.total_plasma.wrapping_add(1),
            19 => b.public_key.push(0x99),
            _ => b.signature.push(0x77),
        }
        prop_assert!(!a.equal_bytes(&b));

        // Momentum v1 vs v2 hash consensus rule:
        // v1 ignores next_fusion_price / next_work_price; v2 includes both.
        let mut m1 = gen_momentum(g);
        m1.version = 1;
        let h1_before = m1.compute_hash();
        m1.next_fusion_price = m1.next_fusion_price.wrapping_add(12345);
        m1.next_work_price = m1.next_work_price.wrapping_add(67890);
        prop_assert_eq!(m1.compute_hash(), h1_before);

        let mut m2 = m1.clone();
        m2.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
        let h2_before = m2.compute_hash();
        if g.bool() {
            m2.next_fusion_price = m2.next_fusion_price.wrapping_add(1);
        } else {
            m2.next_work_price = m2.next_work_price.wrapping_add(1);
        }
        prop_assert_ne!(m2.compute_hash(), h2_before);

        // MomentumContent::hash() MUST NOT sort and empty content hashes to EMPTY_SHA3 (never Hash::ZERO).
        let empty_sha3 = Hash::from_hex(EMPTY_SHA3_HEX).unwrap();
        prop_assert_eq!(MomentumContent::empty().hash(), empty_sha3);
        prop_assert_ne!(MomentumContent::empty().hash(), Hash::ZERO);

        let h_a = gen_account_header(g);
        let h_b = gen_account_header(g);
        if h_a != h_b {
            let c1 = MomentumContent(vec![h_a, h_b]);
            let c2 = MomentumContent(vec![h_b, h_a]);
            prop_assert_ne!(c1.hash(), c2.hash());
        }

        // Oversized WireInt (>= 2^256) MUST NOT be truncated to 32 bytes in AccountBlock::compute_hash().
        let mut ab_big = AccountBlock::default();
        let mut be = [0u8; 33];
        be[0] = 1;
        be[32] = g.u8();
        let tail = be[32];
        ab_big.amount = WireInt::from_be_unsigned(&be);
        let ab_small = AccountBlock {
            amount: WireInt::from_u64(u64::from(tail)),
            ..Default::default()
        };
        prop_assert_ne!(ab_big.compute_hash(), ab_small.compute_hash());
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// 8. #672 (1217f4fc): Defensively copy cached blocks — complete deep isolation
// ---------------------------------------------------------------------------

#[test]
fn prop_defensively_copy_cached_blocks_1217f4() {
    check_prop("bug672_defensive_copy_deep_independence", |g| {
        let orig = gen_account_block(g, 2, true);
        let orig_hash = orig.compute_hash();
        let orig_pb = orig.to_proto().encode_to_vec();
        let orig_json = orig.marshal_json().unwrap();

        let mut c1 = orig.copy();
        let mut c2 = orig.clone();
        prop_assert_eq!(c1, orig);
        prop_assert_eq!(c2, orig);

        // Mutate every mutable buffer and nested descendant in both copies.
        for copy in [&mut c1, &mut c2] {
            copy.version = copy.version.wrapping_add(7);
            copy.height = copy.height.wrapping_add(9);
            copy.amount = WireInt::from_i64(-999);
            copy.nonce.data[0] ^= 0xff;
            copy.data.push(0xaa);
            copy.public_key.push(0xbb);
            copy.signature.push(0xcc);
            if let Some(first) = copy.descendant_blocks.first_mut() {
                first.height = first.height.wrapping_add(1);
                first.data.push(0xdd);
            } else {
                copy.descendant_blocks.push(AccountBlock::default());
            }
        }

        // Original MUST remain 100% untouched.
        prop_assert_eq!(orig.compute_hash(), orig_hash);
        prop_assert_eq!(orig.to_proto().encode_to_vec(), orig_pb);
        prop_assert_eq!(orig.marshal_json().unwrap(), orig_json);
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// 9. Signature public-key length error & verification invariants
// ---------------------------------------------------------------------------

#[test]
fn prop_signature_pubkey_length_guard() {
    check_prop("nom_signature_pubkey_length_guard", |g| {
        let len = *g.one_of(&[0usize, 1, 16, 31, 33, 64]);
        let bad_pk = g.bytes(len..=len);
        let sig = g.bytes(0..=64);

        let ab = AccountBlock {
            public_key: bad_pk.clone(),
            signature: sig.clone(),
            ..Default::default()
        };
        prop_assert!(!ab.is_valid_signature());

        let m = Momentum {
            public_key: bad_pk,
            signature: sig,
            ..Default::default()
        };
        prop_assert!(!m.is_valid_signature());
        Ok(())
    });
}
