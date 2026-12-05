use std::fs::File;
use std::hint::black_box;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey, Verifier as _, VerifyingKey};
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::Num;

use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{
    PlasmaVariables, ABI_BRIDGE, ABI_STAKE, STAKE_METHOD_NAME, WRAP_TOKEN_METHOD_NAME,
};
use zenon_chain::cache::storage::{new_cache_db_manager, CacheManager};
use zenon_chain::store::Genesis;
use zenon_chain::{new_chain_with_params, Chain, ChainDb};
use zenon_common::db::{new_leveldb, new_leveldb_manager, patch_hash, Patch};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, PILLAR_CONTRACT, STAKE_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{new_consensus_with_params, Consensus, ConsensusVerifier};
use zenon_genesis::{make_embedded_genesis_config_with_params, mock, new_genesis_with_params};
use zenon_nom::rlp::{
    decode_account_block, decode_momentum, encode_account_block, encode_momentum,
};
use zenon_nom::{
    deserialize_account_block, deserialize_momentum, AccountBlock, DescendantBlocks,
    DetailedMomentum, Momentum, MomentumContent, Nonce, BLOCK_TYPE_USER_SEND,
};
use zenon_pow::dp::DynamicPlasma;
use zenon_protocol::{new_chain_bridge_with_clock, tokio_now, ChainBridge, FatalHandler};
use zenon_vm::verifier::{
    new_verifier_with_params, CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use zenon_vm::{canonical_base_plasma_with_params, new_supervisor_with_params, VmExecError};
use zenon_wallet::crypto::verify_signature;

fn bench_ns<F: FnMut()>(name: &str, mut f: F) -> f64 {
    let warm = Instant::now();
    let mut iters: u64 = 1;
    while warm.elapsed() < Duration::from_millis(50) {
        for _ in 0..iters {
            f();
        }
        iters = iters.saturating_mul(2).min(1_000_000);
    }

    let target = Duration::from_millis(300);
    let mut n: u64 = 64;
    loop {
        let t0 = Instant::now();
        for _ in 0..n {
            f();
        }
        let dt = t0.elapsed();
        if dt >= target {
            let ns = dt.as_nanos() as f64 / n as f64;
            println!("RUST_TIER1 {:<32} {:>10.2} ns/op  (n={})", name, ns, n);
            return ns;
        }
        let scale = (target.as_secs_f64() / dt.as_secs_f64().max(1e-9)).clamp(2.0, 100.0);
        n = ((n as f64 * scale * 1.1) as u64).max(n * 2);
    }
}

fn make_test_account_block() -> (AccountBlock, SigningKey) {
    let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
    let data = ABI_STAKE
        .pack_method(STAKE_METHOD_NAME, &[AbiValue::Int64(2_592_000)])
        .unwrap();
    let mut seed = [0u8; 32];
    for (i, b) in seed.iter_mut().enumerate() {
        *b = (i + 1) as u8;
    }
    let sk = SigningKey::from_bytes(&seed);
    let vk = sk.verifying_key();

    let mut ab = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        hash: Hash::ZERO,
        previous_hash: Hash::from_hex(
            "1111111111111111111111111111111111111111111111111111111111111111",
        )
        .unwrap(),
        height: 42,
        momentum_acknowledged: HashHeight {
            hash: Hash::from_hex(
                "2222222222222222222222222222222222222222222222222222222222222222",
            )
            .unwrap(),
            height: 100_000,
        },
        address: addr,
        to_address: STAKE_CONTRACT,
        amount: BigInt::from(100_000_000u64),
        token_standard: ZNN_TOKEN_STANDARD,
        from_block_hash: Hash::ZERO,
        descendant_blocks: DescendantBlocks(Vec::new()),
        data,
        fused_plasma: 21_000,
        difficulty: 0,
        nonce: Nonce {
            data: [1, 2, 3, 4, 5, 6, 7, 8],
        },
        base_plasma: 21_000,
        total_plasma: 21_000,
        changes_hash: Hash::from_hex(
            "3333333333333333333333333333333333333333333333333333333333333333",
        )
        .unwrap(),
        public_key: vk.as_bytes().to_vec(),
        signature: Vec::new(),
    };
    ab.hash = ab.compute_hash();
    ab.signature = sk.sign(ab.hash.as_bytes()).to_bytes().to_vec();
    (ab, sk)
}

fn make_test_momentum(num_blocks: usize) -> Momentum {
    let mut seed = [0u8; 32];
    for (i, b) in seed.iter_mut().enumerate() {
        *b = (i + 33) as u8;
    }
    let sk = SigningKey::from_bytes(&seed);
    let vk = sk.verifying_key();
    let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
    let mut content = Vec::with_capacity(num_blocks);
    for i in 0..num_blocks {
        let mut h = [0u8; 32];
        h[..8].copy_from_slice(&((i + 1) as u64).to_be_bytes());
        content.push(AccountHeader {
            address: addr,
            hash_height: HashHeight {
                hash: Hash::from_bytes(&h).unwrap(),
                height: (i + 10) as u64,
            },
        });
    }
    let mut m = Momentum {
        version: 1,
        chain_identifier: 1,
        hash: Hash::ZERO,
        previous_hash: Hash::from_hex(
            "4444444444444444444444444444444444444444444444444444444444444444",
        )
        .unwrap(),
        height: 100_001,
        timestamp_unix: 1_700_000_000,
        timestamp: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        data: Vec::new(),
        content: MomentumContent(content),
        changes_hash: Hash::from_hex(
            "5555555555555555555555555555555555555555555555555555555555555555",
        )
        .unwrap(),
        public_key: vk.as_bytes().to_vec(),
        signature: Vec::new(),
        next_fusion_price: 0,
        next_work_price: 0,
    };
    m.hash = m.compute_hash();
    m.signature = sk.sign(m.hash.as_bytes()).to_bytes().to_vec();
    m
}

struct KvOp {
    key: Vec<u8>,
    val: Vec<u8>,
    del: bool,
}

fn make_test_patch_ops(entries: usize, val_len: usize) -> Vec<KvOp> {
    let val: Vec<u8> = (0..val_len)
        .map(|i| (i.wrapping_mul(31) + 7) as u8)
        .collect();
    let mut ops = Vec::with_capacity(entries);
    for i in 0..entries {
        let mut k = vec![0u8; 34];
        k[0] = (i % 9 + 1) as u8;
        k[1..9].copy_from_slice(&((i as u64).wrapping_mul(0x9e3779b97f4a7c15)).to_be_bytes());
        k[9..17].copy_from_slice(&(i as u64).to_be_bytes());
        if i % 11 == 10 {
            ops.push(KvOp {
                key: k,
                val: Vec::new(),
                del: true,
            });
        } else {
            ops.push(KvOp {
                key: k,
                val: val.clone(),
                del: false,
            });
        }
    }
    ops
}

fn build_patch(ops: &[KvOp]) -> Patch {
    let mut p = Patch::new();
    for op in ops {
        if op.del {
            p.delete(&op.key);
        } else {
            p.put(&op.key, &op.val);
        }
    }
    p
}

fn run_ed25519_benchmarks(ab: &AccountBlock) {
    // Both cold and cached paths strictly use cofactorless RFC 8032 `VerifyingKey::verify`
    // (NEVER `verify_strict`, per Trap T3 / RS-17 / Go `crypto/ed25519.Verify` parity).
    let pub_bytes = ab.public_key.clone();
    let msg = ab.hash.as_bytes().to_vec();
    let sig_bytes = ab.signature.clone();

    let cold_wrapper_ns = bench_ns("Ed25519VerifyCold", || {
        let ok = verify_signature(
            black_box(&pub_bytes),
            black_box(&msg),
            black_box(&sig_bytes),
        )
        .unwrap();
        assert!(ok);
    });

    let pk_arr: [u8; 32] = pub_bytes.as_slice().try_into().unwrap();
    let sig_arr: [u8; 64] = sig_bytes.as_slice().try_into().unwrap();
    let sig_obj = ed25519_dalek::Signature::from_bytes(&sig_arr);

    let cold_direct_ns = bench_ns("Ed25519VerifyColdDirect", || {
        let vk = VerifyingKey::from_bytes(black_box(&pk_arr)).unwrap();
        vk.verify(black_box(&msg), black_box(&sig_obj)).unwrap();
    });

    let vk = VerifyingKey::from_bytes(&pk_arr).unwrap();
    let cached_ns = bench_ns("Ed25519VerifyCached", || {
        black_box(&vk)
            .verify(black_box(&msg), black_box(&sig_obj))
            .unwrap();
    });

    let gain_vs_wrapper = 100.0 * (cold_wrapper_ns - cached_ns) / cold_wrapper_ns;
    let gain_vs_direct = 100.0 * (cold_direct_ns - cached_ns) / cold_direct_ns;
    println!(
        "RUST_ED25519_GAIN cold_wrapper={:.2}us cold_direct={:.2}us cached={:.2}us gain_vs_wrapper={:.2}% gain_vs_direct={:.2}%",
        cold_wrapper_ns / 1000.0,
        cold_direct_ns / 1000.0,
        cached_ns / 1000.0,
        gain_vs_wrapper,
        gain_vs_direct
    );
}

fn run_tier1(ed25519_only: bool) {
    let (ab, _sk) = make_test_account_block();
    if ed25519_only {
        run_ed25519_benchmarks(&ab);
        return;
    }

    // 1. BigInt 256-bit add/mul/div & dp::next_resource_price
    let x = BigInt::from_str_radix(
        "f123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        16,
    )
    .unwrap();
    let y = BigInt::from_str_radix(
        "0edcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
        16,
    )
    .unwrap();
    let y2 = BigInt::from_str_radix(
        "8edcba9876543210fedcba9876543210fedcba9876543210fedcba9876543211",
        16,
    )
    .unwrap();
    let prod = &x * &y2;
    let denom = BigInt::from_str_radix(
        "3141592653589793238462643383279502884197169399375105820974944592",
        16,
    )
    .unwrap();

    bench_ns("BigInt256Add", || {
        black_box(black_box(&x) + black_box(&y));
    });
    bench_ns("BigInt256Mul", || {
        black_box(black_box(&x) * black_box(&y2));
    });
    bench_ns("BigInt512Div256", || {
        black_box(black_box(&prod).div_floor(black_box(&denom)));
    });

    let dp_cfg = PlasmaVariables {
        max_base_plasma_in_momentum: 2_100_000,
        fused_plasma_target: 1_050_000,
        pow_plasma_target: 420_000,
        max_price_change_percent: 12,
        price_change_denominator: 8,
    };
    let dp = DynamicPlasma::with_prices(12_500, 15_000, dp_cfg);
    let mut toggle = 0usize;
    bench_ns("DpNextResourcePrice", || {
        let used = if toggle & 1 == 0 { 1_680_000 } else { 420_000 };
        toggle = toggle.wrapping_add(1);
        black_box(dp.next_fusion_price(black_box(used)));
    });

    // 2. AccountBlock::compute_hash & Momentum::compute_hash
    let m0 = make_test_momentum(0);
    let m10 = make_test_momentum(10);

    bench_ns("AccountBlockComputeHash", || {
        black_box(black_box(&ab).compute_hash());
    });
    bench_ns("MomentumComputeHash0", || {
        black_box(black_box(&m0).compute_hash());
    });
    bench_ns("MomentumComputeHash10", || {
        black_box(black_box(&m10).compute_hash());
    });

    // 3. Patch::dump + PatchHash (1KB & 14KB)
    let ops_1k = make_test_patch_ops(10, 66);
    let p_1k = build_patch(&ops_1k);
    let ops_14k = make_test_patch_ops(110, 100);
    let p_14k = build_patch(&ops_14k);
    println!(
        "RUST_PATCH_SIZES 1KB={} bytes | 14KB={} bytes",
        p_1k.dump().len(),
        p_14k.dump().len()
    );

    bench_ns("PatchBuildDump1KB", || {
        let p = build_patch(black_box(&ops_1k));
        black_box(p.dump().len());
    });
    bench_ns("PatchBuildHash1KB", || {
        let p = build_patch(black_box(&ops_1k));
        black_box(patch_hash(&p));
    });
    bench_ns("PatchHashOnly1KB", || {
        black_box(patch_hash(black_box(&p_1k)));
    });
    bench_ns("PatchBuildDump14KB", || {
        let p = build_patch(black_box(&ops_14k));
        black_box(p.dump().len());
    });
    bench_ns("PatchBuildHash14KB", || {
        let p = build_patch(black_box(&ops_14k));
        black_box(patch_hash(&p));
    });
    bench_ns("PatchHashOnly14KB", || {
        black_box(patch_hash(black_box(&p_14k)));
    });

    // 4. Bech32 encode/decode & Base64 decode
    let pillar_str = "z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg";
    bench_ns("Bech32Encode", || {
        black_box(black_box(&PILLAR_CONTRACT).to_string());
    });
    bench_ns("Bech32Decode", || {
        black_box(Address::parse(black_box(pillar_str)).unwrap());
    });
    let raw64: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(7)).collect();
    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw64);
    bench_ns("Base64Decode64B", || {
        black_box(
            base64::engine::general_purpose::STANDARD
                .decode(black_box(b64.as_bytes()))
                .unwrap(),
        );
    });

    // 5. RLP & Protobuf encode/decode
    let ab_rlp = encode_account_block(&ab).unwrap();
    let m10_rlp = encode_momentum(&m10);
    let ab_proto = ab.serialize().unwrap();
    let m0_proto = m0.serialize().unwrap();
    let m10_proto = m10.serialize().unwrap();
    println!(
        "RUST_WIRE_SIZES ab_rlp={} m10_rlp={} ab_proto={} m0_proto={} m10_proto={}",
        ab_rlp.len(),
        m10_rlp.len(),
        ab_proto.len(),
        m0_proto.len(),
        m10_proto.len()
    );

    bench_ns("RLPEncodeAccountBlock", || {
        black_box(encode_account_block(black_box(&ab)).unwrap());
    });
    bench_ns("RLPDecodeAccountBlock", || {
        black_box(decode_account_block(black_box(&ab_rlp)).unwrap());
    });
    bench_ns("RLPEncodeMomentum10", || {
        black_box(encode_momentum(black_box(&m10)));
    });
    bench_ns("RLPDecodeMomentum10", || {
        black_box(decode_momentum(black_box(&m10_rlp)).unwrap());
    });

    bench_ns("ProtoEncodeAccountBlock", || {
        black_box(black_box(&ab).serialize().unwrap());
    });
    bench_ns("ProtoDecodeAccountBlock", || {
        black_box(deserialize_account_block(black_box(&ab_proto)).unwrap());
    });
    bench_ns("ProtoEncodeMomentum0", || {
        black_box(black_box(&m0).serialize().unwrap());
    });
    bench_ns("ProtoDecodeMomentum0", || {
        black_box(deserialize_momentum(black_box(&m0_proto)).unwrap());
    });
    bench_ns("ProtoEncodeMomentum10", || {
        black_box(black_box(&m10).serialize().unwrap());
    });
    bench_ns("ProtoDecodeMomentum10", || {
        black_box(deserialize_momentum(black_box(&m10_proto)).unwrap());
    });

    // 6. Ed25519 single verify (cofactorless RFC 8032 `VerifyingKey::verify`: cold vs cached)
    run_ed25519_benchmarks(&ab);

    // 7. ABI pack/unpack (Stake & Bridge)
    let stake_args = [AbiValue::Int64(2_592_000)];
    let stake_data = ABI_STAKE
        .pack_method(STAKE_METHOD_NAME, &stake_args)
        .unwrap();
    bench_ns("ABIPackStake", || {
        black_box(
            ABI_STAKE
                .pack_method(STAKE_METHOD_NAME, black_box(&stake_args))
                .unwrap(),
        );
    });
    bench_ns("ABIUnpackStake", || {
        black_box(
            ABI_STAKE
                .unpack_method(STAKE_METHOD_NAME, black_box(&stake_data))
                .unwrap(),
        );
    });

    let bridge_args = [
        AbiValue::Uint32(2),
        AbiValue::Uint32(1),
        AbiValue::String("0x742d35Cc6634C0532925a3b844Bc454e4438f44e".to_string()),
    ];
    let bridge_data = ABI_BRIDGE
        .pack_method(WRAP_TOKEN_METHOD_NAME, &bridge_args)
        .unwrap();
    bench_ns("ABIPackBridgeWrap", || {
        black_box(
            ABI_BRIDGE
                .pack_method(WRAP_TOKEN_METHOD_NAME, black_box(&bridge_args))
                .unwrap(),
        );
    });
    bench_ns("ABIUnpackBridgeWrap", || {
        black_box(
            ABI_BRIDGE
                .unpack_method(WRAP_TOKEN_METHOD_NAME, black_box(&bridge_data))
                .unwrap(),
        );
    });
}

fn load_archive(path: &Path) -> (Vec<Arc<DetailedMomentum>>, u64, u64) {
    let f = File::open(path).expect("open archive");
    let mut br = BufReader::with_capacity(4 * 1024 * 1024, f);
    let mut hdr = [0u8; 40];
    br.read_exact(&mut hdr).expect("read hdr");
    assert_eq!(&hdr[0..8], b"ZNNA0001");
    let start_h = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
    let end_h = u64::from_le_bytes(hdr[16..24].try_into().unwrap());
    let mom_count = u64::from_le_bytes(hdr[24..32].try_into().unwrap()) as usize;

    let mut out = Vec::with_capacity(mom_count);
    let mut u32_buf = [0u8; 4];
    for _ in 0..mom_count {
        br.read_exact(&mut u32_buf).unwrap();
        let mom_len = u32::from_le_bytes(u32_buf) as usize;
        let mut mom_raw = vec![0u8; mom_len];
        br.read_exact(&mut mom_raw).unwrap();
        let momentum = deserialize_momentum(&mom_raw).expect("deser mom");

        br.read_exact(&mut u32_buf).unwrap();
        let num_blocks = u32::from_le_bytes(u32_buf) as usize;
        let mut blocks = Vec::with_capacity(num_blocks);
        for _ in 0..num_blocks {
            br.read_exact(&mut u32_buf).unwrap();
            let blk_len = u32::from_le_bytes(u32_buf) as usize;
            let mut blk_raw = vec![0u8; blk_len];
            br.read_exact(&mut blk_raw).unwrap();
            let ab = deserialize_account_block(&blk_raw).expect("deser ab");
            blocks.push(ab);
        }
        out.push(Arc::new(DetailedMomentum {
            momentum,
            account_blocks: blocks,
        }));
    }
    (out, start_h, end_h)
}

fn run_replay(
    label: &str,
    archive_path: &Path,
    genesis: Arc<dyn Genesis>,
    params: Arc<ProtocolParams>,
    batch_size: usize,
    split_height: u64,
) {
    let (items, start_h, end_h) = load_archive(archive_path);
    assert_eq!(items[0].momentum.height, 1);
    assert_eq!(
        items[0].momentum.hash,
        genesis.get_genesis_momentum().hash,
        "genesis hash mismatch for {}",
        label
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path();
    let chain_mgr = new_leveldb_manager(data_dir.join("nom")).expect("open nom");
    let cache_mgr = new_cache_db_manager(data_dir).expect("open cache");
    let chain: Arc<dyn Chain> = new_chain_with_params(
        ChainDb::from_ldb(Arc::clone(&chain_mgr)),
        Arc::clone(&cache_mgr) as Arc<dyn CacheManager>,
        Some(Arc::clone(&genesis)),
        Arc::clone(&params),
    );
    let (cons_db, cons_fjall) = new_leveldb(data_dir.join("consensus")).expect("open cons");
    let consensus_impl =
        new_consensus_with_params(cons_db, Arc::clone(&chain), Arc::clone(&params), false);
    let consensus: Arc<dyn Consensus> = Arc::clone(&consensus_impl) as Arc<dyn Consensus>;
    let consensus_verifier: Arc<dyn ConsensusVerifier> = consensus_impl;

    let params_for_plasma = Arc::clone(&params);
    let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
        let Some(ch) = chain_opt else {
            return Err(VerifierError::Other("chain missing".into()));
        };
        canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma)).map_err(
            |err| match err {
                VmExecError::Verifier(v) => v,
                other => VerifierError::Other(other.to_string()),
            },
        )
    });

    let verifier: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
        Arc::clone(&chain),
        Some(Arc::clone(&consensus)),
        canonical_fn,
        Arc::clone(&params),
    ));
    let supervisor = Arc::new(new_supervisor_with_params(
        Some(Arc::clone(&chain)),
        Some(Arc::clone(&consensus)),
        Arc::clone(&params),
    ));
    let fatal: FatalHandler = Arc::new(|code, msg| panic!("fatal({}): {}", code, msg));
    let cb: Arc<dyn ChainBridge> = Arc::new(new_chain_bridge_with_clock(
        Arc::clone(&chain),
        consensus_verifier,
        Arc::clone(&verifier),
        Arc::clone(&supervisor),
        fatal,
        tokio_now(),
    ));

    chain.init().expect("chain init");
    consensus.init().expect("consensus init");
    chain.start().expect("chain start");
    consensus.start().expect("consensus start");

    let to_replay = &items[1..];
    let total_blocks: u64 = to_replay
        .iter()
        .map(|dm| dm.account_blocks.len() as u64)
        .sum();

    let t_start = Instant::now();
    let mut t_split: Option<Instant> = None;
    let mut split_last_h: u64 = 0;
    let mut split_moms: u64 = 0;
    let mut split_blocks: u64 = 0;
    let mut done_moms: u64 = 0;
    let mut done_blocks: u64 = 0;

    for chunk in to_replay.chunks(batch_size) {
        let (idx, err) = cb.insert_chain(chunk);
        if let Some(e) = err {
            let h = chunk[idx.min(chunk.len() - 1)].momentum.height;
            panic!(
                "[{}] insert_chain failed at idx={} h={}: {:?}",
                label, idx, h, e
            );
        }
        for dm in chunk {
            done_moms += 1;
            done_blocks += dm.account_blocks.len() as u64;
        }
        let last_h = chunk.last().unwrap().momentum.height;
        if split_height > 0 && t_split.is_none() && last_h >= split_height {
            t_split = Some(Instant::now());
            split_last_h = last_h;
            split_moms = done_moms;
            split_blocks = done_blocks;
        }
    }
    let elapsed = t_start.elapsed();

    let ms = chain.get_frontier_momentum_store().expect("frontier store");
    let frontier = ms.get_frontier_momentum().unwrap().unwrap();
    let expected_tip = items.last().unwrap().momentum.hash;
    assert_eq!(frontier.height, end_h);
    assert_eq!(frontier.hash, expected_tip);

    let us_per_mom = elapsed.as_micros() as f64 / done_moms as f64;
    let mom_per_sec = done_moms as f64 / elapsed.as_secs_f64();
    println!(
        "RUST_REPLAY {:<12} heights={}..={} moms={} blocks={} batch={} elapsed={:.3}s rate={:.1} mom/s latency={:.1} us/mom tip={}",
        label,
        start_h + 1,
        end_h,
        done_moms,
        total_blocks,
        batch_size,
        elapsed.as_secs_f64(),
        mom_per_sec,
        us_per_mom,
        frontier.hash
    );

    if let Some(ts) = t_split {
        let d1 = ts.duration_since(t_start);
        let d2 = elapsed - d1;
        let m2 = done_moms - split_moms;
        let b2 = done_blocks - split_blocks;
        println!(
            "  segment_1 (2..={}):      moms={} blocks={} elapsed={:.3}s rate={:.1} mom/s latency={:.1} us/mom",
            split_last_h,
            split_moms,
            split_blocks,
            d1.as_secs_f64(),
            split_moms as f64 / d1.as_secs_f64(),
            d1.as_micros() as f64 / split_moms as f64
        );
        println!(
            "  segment_2 ({}..={}): moms={} blocks={} elapsed={:.3}s rate={:.1} mom/s latency={:.1} us/mom",
            split_last_h + 1,
            end_h,
            m2,
            b2,
            d2.as_secs_f64(),
            m2 as f64 / d2.as_secs_f64(),
            d2.as_micros() as f64 / m2 as f64
        );
    }

    // DB Micro-benchmarks on the live replayed FjallDb/LdbManager
    const N1: usize = 50_000;
    let t0 = Instant::now();
    for i in 0..N1 {
        let h = 1 + ((i * 997) as u64 % end_h);
        let m = ms.get_momentum_by_height(h).unwrap().unwrap();
        black_box(m.height);
    }
    let d_get_mom = t0.elapsed();

    let acct_store = ms.get_account_store(PILLAR_CONTRACT);
    const N2: usize = 50_000;
    let t0 = Instant::now();
    for _ in 0..N2 {
        let bal = acct_store.get_balance(ZNN_TOKEN_STANDARD).unwrap();
        black_box(bal);
    }
    let d_get_bal = t0.elapsed();

    const N3: usize = 10_000;
    let t0 = Instant::now();
    for _ in 0..N3 {
        let sporks = ms.get_all_defined_sporks().unwrap();
        black_box(sporks.len());
    }
    let d_spork = t0.elapsed();

    let m1 = ms.get_momentum_by_height(1).unwrap().unwrap();
    let span = frontier.timestamp_unix - m1.timestamp_unix;
    const N4: usize = 2_000;
    let t0 = Instant::now();
    for i in 0..N4 {
        let ts_sec = m1.timestamp_unix + (i as u64) * span / ((N4 + 1) as u64) + 5;
        let ts: SystemTime = UNIX_EPOCH + Duration::from_secs(ts_sec);
        let m = ms.get_momentum_before_time(ts).unwrap().unwrap();
        black_box(m.height);
    }
    let d_before = t0.elapsed();

    println!(
        "RUST_DB_MICRO {:<10} (h={}): GetMomentumByHeight={:.1} ns/op | GetBalance={:.1} ns/op | GetAllDefinedSporks={:.1} ns/op | GetMomentumBeforeTime={:.1} ns/op",
        label,
        end_h,
        d_get_mom.as_nanos() as f64 / N1 as f64,
        d_get_bal.as_nanos() as f64 / N2 as f64,
        d_spork.as_nanos() as f64 / N3 as f64,
        d_before.as_nanos() as f64 / N4 as f64,
    );

    let _ = consensus.stop();
    let _ = chain.stop();
    drop(cons_fjall);
}

fn resolve_data_dir(args: &[String]) -> PathBuf {
    for i in 0..args.len() {
        if args[i] == "--data-dir" {
            if let Some(val) = args.get(i + 1) {
                return PathBuf::from(val);
            }
        }
    }
    if let Ok(env_dir) = std::env::var("ZENON_BASELINE_DIR") {
        if !env_dir.is_empty() {
            return PathBuf::from(env_dir);
        }
    }
    PathBuf::from("test/.scratch/v1-baseline")
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let ed25519_only = args.iter().any(|a| a == "--ed25519-only");
    let has_mode_flag = ed25519_only || args.iter().any(|a| a == "--tier1" || a == "--tier2");
    let do_tier1 = !has_mode_flag || ed25519_only || args.iter().any(|a| a == "--tier1");
    let do_tier2 = !has_mode_flag || args.iter().any(|a| a == "--tier2");

    if do_tier1 {
        run_tier1(ed25519_only);
    }

    if do_tier2 {
        let base = resolve_data_dir(&args);

        // Tier 2b: Dense 10-block/momentum offline replay (Mock genesis, heights 2..=1,001)
        let mut mock_params = ProtocolParams::default();
        mock_params.spork_address = mock::EMBEDDED_GENESIS.spork_address;
        let mock_params = Arc::new(mock_params);
        let mock_gen = new_genesis_with_params(&mock::EMBEDDED_GENESIS, Arc::clone(&mock_params));
        run_replay(
            "tier2b_dense",
            &base.join("dense_stress_archive.bin"),
            mock_gen,
            mock_params,
            100,
            0,
        );

        // Tier 2a: Alphanet offline replay (Mainnet genesis, heights 2..=30,000)
        let alpha_params = Arc::new(ProtocolParams::default());
        let alpha_gen = make_embedded_genesis_config_with_params(Arc::clone(&alpha_params))
            .expect("embedded genesis");
        let mut alpha_params_spork = (*alpha_params).clone();
        alpha_params_spork.spork_address = alpha_gen.get_spork_address();
        let alpha_params = Arc::new(alpha_params_spork);
        run_replay(
            "tier2a_alpha",
            &base.join("alphanet_archive.bin"),
            alpha_gen,
            alpha_params,
            100,
            10_000,
        );
    }
}
