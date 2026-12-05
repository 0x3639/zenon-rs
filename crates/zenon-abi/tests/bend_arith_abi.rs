//! Live differential parity between the formal Bend 2.0.40 `arith_abi` model
//! (`test/bend/arith_abi/{arith_abi,trace}.bend`) and `zenon-abi`:
//!
//! - `QAbiU256`   vs [`zenon_abi::abi::u256`] / `pack_method("uint256"|"int256")`.
//! - `QAbiAlias`  vs the issue #269 aliased dynamic-element budget guard in `AbiContract::unpack_method`.
//! - `QAbiRepack` vs PR #339 `check_no_trailing_bytes` + canonical `repack_method` precedence.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use zenon_abi::abi::{u256, AbiContract, AbiValue, WORD_SIZE};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{I512, U256, U512};

const HEADER: &str = "\
import Base
import ./arith_abi/arith_abi.bend as M
import ./arith_abi/trace.bend as T

def main() -> IO(Unit):
  do IO<Unit>:
";

fn bend_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test/bend")
        .canonicalize()
        .expect("test/bend directory exists")
}

fn resolve_native_bend() -> Option<PathBuf> {
    let candidates = [
        env::var("BEND_BIN")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        env::var("BEND_HOME")
            .ok()
            .map(|h| PathBuf::from(h).join("bin/bend")),
        env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join(".bend/bin/bend")),
    ];
    candidates.into_iter().flatten().find(|p| p.is_file())
}

fn docker_image_exists(image: &str) -> bool {
    Command::new("docker")
        .args(["image", "inspect", image])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn resolve_docker_bend_image() -> String {
    if let Ok(explicit) = env::var("BEND_IMAGE") {
        if !explicit.is_empty() {
            assert!(
                docker_image_exists(&explicit),
                "BEND_IMAGE={explicit} is not present in local Docker image cache (build via test/bend/Dockerfile)"
            );
            return explicit;
        }
    }
    for candidate in ["zenon-rs-bend:2.0.40", "go-zenon-bend:2.0.40"] {
        if docker_image_exists(candidate) {
            return candidate.to_string();
        }
    }
    panic!(
        "Bend 2.0.40 unavailable: install native bend (`BEND_BIN`/`BEND_HOME`) or build local Docker image `zenon-rs-bend:2.0.40` / `go-zenon-bend:2.0.40`"
    );
}

/// Runs one `IO.print(T.Trace.run([...]))` per batch and returns one trace line per batch.
fn run_arith_abi_queries(name: &str, batches: &[Vec<String>]) -> Vec<String> {
    let here = bend_dir();
    let scratch =
        ScratchDir::new(&format!("zenon_abi_bend_arith_{name}")).expect("create scratch dir");
    let dst_rule = scratch.path().join("arith_abi");
    fs::create_dir_all(&dst_rule).expect("create arith_abi dir in scratch");
    for fname in ["arith_abi.bend", "trace.bend"] {
        fs::copy(here.join("arith_abi").join(fname), dst_rule.join(fname))
            .expect("copy arith_abi .bend file");
    }

    let mut program = String::from(HEADER);
    for batch in batches {
        program.push_str("    IO.print(T.Trace.run([");
        program.push_str(&batch.join(", "));
        program.push_str("]))\n");
    }
    fs::write(scratch.path().join("run.bend"), &program).expect("write run.bend");

    let mode = env::var("BEND_MODE").unwrap_or_else(|_| "auto".to_string());
    let native_bin = resolve_native_bend();
    let use_native = match mode.as_str() {
        "native" => {
            assert!(
                native_bin.is_some(),
                "BEND_MODE=native requested but no native bend binary found"
            );
            true
        }
        "docker" => false,
        _ => native_bin.is_some(),
    };

    let output = if use_native {
        Command::new(native_bin.expect("native bend binary"))
            .arg("run.bend")
            .current_dir(scratch.path())
            .env("BEND_NO_TELEMETRY", "1")
            .output()
            .expect("spawn native bend")
    } else {
        let image = resolve_docker_bend_image();
        let mount = format!("{}:/work:ro", scratch.path().display());
        Command::new("docker")
            .args([
                "run",
                "--rm",
                "--network",
                "none",
                "-v",
                &mount,
                "-w",
                "/work",
                &image,
                "run.bend",
            ])
            .output()
            .expect("spawn docker bend")
    };

    assert!(
        output.status.success(),
        "bend {name} exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8(output.stdout).expect("bend stdout is UTF-8");
    let lines: Vec<String> = stdout.lines().map(str::to_owned).collect();
    assert_eq!(
        lines.len(),
        batches.len(),
        "expected {} trace lines from bend, got {}:\n{stdout}",
        batches.len(),
        lines.len()
    );
    lines
}

fn assert_trace_parity(label: &str, bend_line: &str, rust_parts: &[String], cases: &[String]) {
    let bend_parts: Vec<&str> = bend_line.split(" | ").collect();
    assert_eq!(
        bend_parts.len(),
        rust_parts.len(),
        "{label}: Bend returned {} results for {} queries",
        bend_parts.len(),
        rust_parts.len()
    );
    for ((bend, rust), case) in bend_parts.iter().zip(rust_parts).zip(cases) {
        assert_eq!(
            *bend, rust,
            "{label}: Bend vs zenon-abi mismatch on case `{case}`"
        );
    }
}

fn bend_bool(b: bool) -> &'static str {
    if b {
        "True{}"
    } else {
        "False{}"
    }
}

fn bend_nat_list(vals: &[u8]) -> String {
    let items: Vec<String> = vals.iter().map(|&b| format!("{b}n")).collect();
    format!("[{}]", items.join(", "))
}

/// Bend literals are capped at `u32::MAX`; larger (`< 2^48` runtime cap) naturals are built as
/// `hi * 2^32 + lo` expressions.
fn bend_nat(v: u64) -> String {
    match u32::try_from(v) {
        Ok(small) => format!("{small}n"),
        Err(_) => format!(
            "Nat.add(Nat.mul({}n, Nat.pow(2n, 32n)), {}n)",
            v >> 32,
            v & 0xffff_ffff
        ),
    }
}

fn bend_sint(v: i64) -> String {
    let sign = if v < 0 { "M.Neg{}" } else { "M.Pos{}" };
    format!("M.SInt{{{sign}, {}}}", bend_nat(v.unsigned_abs()))
}

fn word(v: usize) -> [u8; WORD_SIZE] {
    u256(I512::from_u64(v as u64))
}

/// Deterministic SplitMix64 stream so the generated corpus is stable across runs.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// === QAbiU256 ================================================================

/// Bend 2.0.40 runtime `Nat`s are capped at `2^48 - 1` (literals at `u32::MAX`), so the model is
/// queried at representable widths: `Wrap.abi_u256(a, 2^k)` (Euclidean `a mod 2^k`) MUST equal the
/// low `k` bits of `abi::u256(a)` (`a mod 2^256`) for `k in {8, 40}` and `|a| < 2^48`. Full-width
/// 256-bit boundaries are pinned Rust-side below and by `abi::tests::prop_u256_*` + `abi.json`.
#[test]
fn bend_arith_abi_u256_pack_parity() {
    let mut values = vec![
        0i64,
        1,
        7,
        127,
        128,
        255,
        256,
        257,
        65_535,
        1 << 32,
        (1 << 47) - 1,
    ];
    for k in [8u32, 40] {
        values.extend([(1i64 << k) - 1, 1 << k, (1 << k) + 1]);
    }
    let negs: Vec<i64> = values.iter().filter(|&&v| v != 0).map(|v| -v).collect();
    values.extend(negs);

    let mut batch = Vec::new();
    let mut rust = Vec::new();
    let mut cases = Vec::new();
    for (k, base_expr) in [(8u32, "256n"), (40, "Nat.pow(2n, 40n)")] {
        for &v in &values {
            let a = I512::from_i64(v);
            batch.push(format!("M.QAbiU256{{{}, {base_expr}}}", bend_sint(v)));
            let low = U256::from_be_slice(&u256(a)).unwrap().low_u64() & ((1u64 << k) - 1);
            rust.push(format!("u256 {low}"));
            cases.push(format!("a={v} base=2^{k}"));
        }
    }
    let lines = run_arith_abi_queries("abi_u256", std::slice::from_ref(&batch));
    assert_trace_parity("QAbiU256", &lines[0], &rust, &cases);

    // Full-width Rust-side pins: `u256` is `a mod_floor 2^256`, and whenever the fixed-width packer
    // accepts `a` its word MUST equal `abi::u256(a)`.
    let one = I512::from_u64(1);
    let p255 = I512::from_uint(U256::P255_M1.widen::<8>());
    let u256_max = I512::from_uint(U256::MAX.widen::<8>());
    let p256 = I512::from_uint(U512::P256);
    let uint_abi = AbiContract::from_json(
        r#"[{"type":"function","name":"u","inputs":[{"name":"v","type":"uint256"}]},
            {"type":"function","name":"i","inputs":[{"name":"v","type":"int256"}]}]"#,
    )
    .unwrap();
    for (a, want) in [
        (I512::NEG_ONE, U256::MAX),
        (u256_max, U256::MAX),
        (p256, U256::ZERO),
        (
            p256.checked_add(I512::from_u64(5)).unwrap(),
            U256::from_u64(5),
        ),
        (
            p256.checked_add(I512::from_u64(3)).unwrap().negate(),
            U256::MAX.wrapping_sub(U256::from_u64(2)),
        ),
        (u256_max.negate(), U256::from_u64(1)),
        (
            p255.checked_add(one).unwrap().negate(),
            U256::P255_M1.wrapping_add(U256::from_u64(1)),
        ),
    ] {
        let w = u256(a);
        assert_eq!(U256::from_be_slice(&w).unwrap(), want, "u256({a})");
        for method in ["u", "i"] {
            if let Ok(packed) = uint_abi.pack_method(method, &[AbiValue::BigInt(a)]) {
                assert_eq!(&packed[4..], &w, "pack_method({method}) word for {a}");
            }
        }
    }
    for a in [I512::ZERO, one, p255, u256_max] {
        assert!(
            uint_abi.pack_method("u", &[AbiValue::BigInt(a)]).is_ok(),
            "uint256 accepts {a}"
        );
    }
    for a in [I512::NEG_ONE, p255, p255.checked_add(one).unwrap().negate()] {
        assert!(
            uint_abi.pack_method("i", &[AbiValue::BigInt(a)]).is_ok(),
            "int256 accepts {a}"
        );
    }
}

// === QAbiAlias (issue #269) ==================================================

/// One element-region slot: `W(claimed_len) || data` laid out at a fixed body offset.
struct Slot {
    claimed_len: usize,
    data_len: usize,
}

/// Element offset reference: into a laid-out slot, or a raw (possibly out-of-range) offset.
#[derive(Clone, Copy)]
enum ElemRef {
    Slot(usize),
    Raw(usize),
}

struct AliasCase {
    name: String,
    slots: Vec<Slot>,
    elems: Vec<ElemRef>,
    truncate: usize,
}

/// Builds the element region `E` (= the `output` slice `for_each_unpack` sees after the array
/// length word) and the matching Bend `DynElem` list.
fn build_alias_region(case: &AliasCase) -> (Vec<u8>, Vec<(usize, usize)>) {
    let n = case.elems.len();
    let mut slot_offsets = Vec::with_capacity(case.slots.len());
    let mut body = Vec::new();
    for slot in &case.slots {
        slot_offsets.push(n * WORD_SIZE + body.len());
        body.extend_from_slice(&word(slot.claimed_len));
        let padded = slot.data_len.div_ceil(WORD_SIZE) * WORD_SIZE;
        body.extend((0..padded).map(|i| {
            if i < slot.data_len {
                b'a' + (i % 26) as u8
            } else {
                0
            }
        }));
    }
    let offsets: Vec<usize> = case
        .elems
        .iter()
        .map(|e| match *e {
            ElemRef::Slot(s) => slot_offsets[s],
            ElemRef::Raw(off) => off,
        })
        .collect();
    let mut region = Vec::new();
    for &off in &offsets {
        region.extend_from_slice(&word(off));
    }
    region.extend_from_slice(&body);
    region.truncate(region.len().saturating_sub(case.truncate));

    // The model consumes the length word actually present at each offset (0 when absent).
    let elems = offsets
        .iter()
        .map(|&off| {
            let len = region
                .get(off..off + WORD_SIZE)
                .map(|w| U256::from_be_slice(w).unwrap())
                // Saturate at the Bend literal cap: `total_len < 2^32`, so the model's bounds
                // check fails exactly as it would for the true (larger) claimed length.
                .map_or(0, |v| {
                    if v.bit_len() > 32 {
                        u32::MAX as usize
                    } else {
                        v.low_u64() as usize
                    }
                });
            (off, len)
        })
        .collect();
    (region, elems)
}

fn alias_corpus() -> Vec<AliasCase> {
    let slot = |claimed_len, data_len| Slot {
        claimed_len,
        data_len,
    };
    let mut cases = vec![
        AliasCase {
            name: "distinct_slots_accepted".into(),
            slots: vec![slot(0, 0), slot(1, 1), slot(33, 33), slot(64, 64)],
            elems: (0..4).map(ElemRef::Slot).collect(),
            truncate: 0,
        },
        AliasCase {
            name: "alias_exact_budget_boundary_accepted".into(),
            slots: vec![slot(64, 64)],
            elems: vec![ElemRef::Slot(0); 3],
            truncate: 0,
        },
        AliasCase {
            name: "alias_over_budget_refused".into(),
            slots: vec![slot(64, 64)],
            elems: vec![ElemRef::Slot(0); 4],
            truncate: 0,
        },
        AliasCase {
            name: "alias_many_small_within_budget".into(),
            slots: vec![slot(1, 1)],
            elems: vec![ElemRef::Slot(0); 5],
            truncate: 0,
        },
        AliasCase {
            name: "offset_points_into_header_zero_len".into(),
            slots: vec![],
            elems: vec![ElemRef::Raw(0)],
            truncate: 0,
        },
        AliasCase {
            name: "offset_out_of_bounds".into(),
            slots: vec![slot(1, 1)],
            elems: vec![ElemRef::Slot(0), ElemRef::Raw(4096)],
            truncate: 0,
        },
        AliasCase {
            name: "claimed_len_exceeds_region".into(),
            slots: vec![slot(200, 32)],
            elems: vec![ElemRef::Slot(0)],
            truncate: 0,
        },
        AliasCase {
            name: "truncated_payload".into(),
            slots: vec![slot(64, 64)],
            elems: vec![ElemRef::Slot(0)],
            truncate: 1,
        },
    ];
    let mut rng = SplitMix(0x5a65_6e6f_6e5f_7632);
    for i in 0..40 {
        let n_slots = 1 + rng.below(3) as usize;
        let slots = (0..n_slots)
            .map(|_| {
                let len = [0usize, 1, 31, 32, 33, 64, 95][rng.below(7) as usize];
                slot(len, len)
            })
            .collect::<Vec<_>>();
        let n_elems = 1 + rng.below(6) as usize;
        let elems = (0..n_elems)
            .map(|_| match rng.below(10) {
                0 => ElemRef::Raw(rng.below(512) as usize),
                _ => ElemRef::Slot(rng.below(n_slots as u64) as usize),
            })
            .collect();
        let truncate = if rng.below(4) == 0 {
            rng.below(48) as usize
        } else {
            0
        };
        cases.push(AliasCase {
            name: format!("gen_{i}"),
            slots,
            elems,
            truncate,
        });
    }
    cases
}

#[test]
fn bend_arith_abi_issue269_aliasing_guard_parity() {
    let contract = AbiContract::from_json(
        r#"[{"type":"function","name":"blobs","inputs":[{"name":"v","type":"bytes[]"}]},
            {"type":"function","name":"strs","inputs":[{"name":"v","type":"string[]"}]}]"#,
    )
    .unwrap();
    let selector = |name: &str| contract.methods[name].id().to_vec();

    let mut batch = Vec::new();
    let mut rust = Vec::new();
    let mut cases = Vec::new();
    let mut accepted = 0usize;
    let mut refused = 0usize;
    for case in alias_corpus() {
        let (region, elems) = build_alias_region(&case);
        let dyn_elems: Vec<String> = elems
            .iter()
            .map(|&(off, len)| format!("M.DynElem{{{off}n, {len}n}}"))
            .collect();
        batch.push(format!(
            "M.QAbiAlias{{[{}], {}n, {WORD_SIZE}n}}",
            dyn_elems.join(", "),
            region.len()
        ));

        let mut outcomes = Vec::new();
        for method in ["blobs", "strs"] {
            let mut calldata = selector(method);
            calldata.extend_from_slice(&word(WORD_SIZE));
            calldata.extend_from_slice(&word(case.elems.len()));
            calldata.extend_from_slice(&region);
            let outcome = match contract.unpack_method(method, &calldata) {
                Err(_) => "alias err".to_string(),
                Ok(values) => {
                    let [AbiValue::Slice(items)] = values.as_slice() else {
                        panic!("{}: expected one slice, got {values:?}", case.name);
                    };
                    let decoded: usize = items
                        .iter()
                        .map(|v| match v {
                            AbiValue::Bytes(b) | AbiValue::RawString(b) => b.len(),
                            AbiValue::String(s) => s.len(),
                            other => panic!("{}: unexpected element {other:?}", case.name),
                        })
                        .sum();
                    format!("alias ok {decoded} {}", items.len())
                }
            };
            outcomes.push(outcome);
        }
        assert_eq!(
            outcomes[0], outcomes[1],
            "{}: bytes[] vs string[] diverge",
            case.name
        );
        if outcomes[0] == "alias err" {
            refused += 1;
        } else {
            accepted += 1;
        }
        rust.push(outcomes.swap_remove(0));
        cases.push(case.name);
    }
    assert!(
        accepted >= 5 && refused >= 5,
        "corpus must exercise both outcomes ({accepted} ok / {refused} err)"
    );

    let lines = run_arith_abi_queries("abi_alias", std::slice::from_ref(&batch));
    assert_trace_parity("QAbiAlias", &lines[0], &rust, &cases);
}

// === QAbiRepack (PR #339) ====================================================

/// zenon-abi's embedded-call calldata pipeline: post-spork `check_no_trailing_bytes` first, then
/// `ValidateSendBlock` (canonical unpack) and the Supervisor pre-hash repack equality check.
fn rust_repack_outcome(contract: &AbiContract, name: &str, dp: bool, data: &[u8]) -> String {
    if dp && contract.check_no_trailing_bytes(data).is_err() {
        return "repack err_trailing".into();
    }
    match contract.repack_method(name, data) {
        Err(_) => {
            assert!(contract.is_canonical_method_call(name, data).is_err());
            "repack err_validate".into()
        }
        Ok(repacked) => {
            let canonical = repacked == data;
            assert_eq!(
                contract.is_canonical_method_call(name, data).unwrap(),
                canonical
            );
            if canonical {
                "repack ok"
            } else {
                "repack err_hash"
            }
            .into()
        }
    }
}

#[test]
fn bend_arith_abi_pr339_repack_and_trailing_bytes_parity() {
    let contract = AbiContract::from_json(
        r#"[{"type":"function","name":"f","inputs":[{"name":"n","type":"uint64"},{"name":"b","type":"bool"},{"name":"p","type":"bytes"}]},
            {"type":"function","name":"g","inputs":[]}]"#,
    )
    .unwrap();
    let pack_f = |n: u64, b: bool, p: &[u8]| {
        contract
            .pack_method(
                "f",
                &[
                    AbiValue::Uint64(n),
                    AbiValue::Bool(b),
                    AbiValue::Bytes(p.to_vec()),
                ],
            )
            .unwrap()
    };

    let mut inputs: Vec<(String, &str, Vec<u8>)> = Vec::new();
    for (i, (n, b, p)) in [
        (0u64, false, &b""[..]),
        (7, true, &b"z"[..]),
        (u64::MAX, true, &[0xffu8; 33][..]),
        (1 << 40, false, &[0u8; 64][..]),
    ]
    .into_iter()
    .enumerate()
    {
        let canonical = pack_f(n, b, p);
        inputs.push((format!("canonical_{i}"), "f", canonical.clone()));
        for extra in [1usize, 31, 32, 33] {
            let mut d = canonical.clone();
            d.extend(std::iter::repeat_n(0xab, extra));
            inputs.push((format!("trailing_{i}_{extra}"), "f", d));
        }
        let mut dirty_uint = canonical.clone();
        dirty_uint[4] = 0x01; // uint64 high padding byte (scalar padding is not validated)
        inputs.push((format!("dirty_uint_padding_{i}"), "f", dirty_uint));
        let mut dirty_bool = canonical.clone();
        dirty_bool[4 + WORD_SIZE + 31] = 0x02; // bool must be 0/1 -> unpack fails
        inputs.push((format!("dirty_bool_{i}"), "f", dirty_bool.clone()));
        dirty_bool.push(0);
        inputs.push((format!("dirty_bool_trailing_{i}"), "f", dirty_bool));
        for cut in [1usize, WORD_SIZE] {
            let mut short = canonical.clone();
            short.truncate(short.len() - cut);
            inputs.push((format!("truncated_{i}_{cut}"), "f", short));
        }
    }
    let sel_f = contract.methods["f"].id().to_vec();
    let sel_g = contract.methods["g"].id().to_vec();
    inputs.push(("selector_only".into(), "f", sel_f.clone()));
    inputs.push(("three_bytes".into(), "f", sel_f[..3].to_vec()));
    inputs.push(("empty".into(), "f", Vec::new()));
    inputs.push(("zero_arg_exact".into(), "g", sel_g));

    let mut batch = Vec::new();
    let mut rust = Vec::new();
    let mut cases = Vec::new();
    for dp in [true, false] {
        for (name, method, data) in &inputs {
            let unpacked = match contract.repack_method(method, data) {
                Ok(r) => format!("Some{{{}}}", bend_nat_list(&r)),
                Err(_) => "None{}".to_string(),
            };
            batch.push(format!(
                "M.QAbiRepack{{{}, {}, {unpacked}}}",
                bend_bool(dp),
                bend_nat_list(data)
            ));
            rust.push(rust_repack_outcome(&contract, method, dp, data));
            cases.push(format!("{name} (dp_enforced={dp})"));
        }
    }
    for want in [
        "repack ok",
        "repack err_trailing",
        "repack err_hash",
        "repack err_validate",
    ] {
        assert!(
            rust.iter().any(|r| r == want),
            "corpus must exercise `{want}`"
        );
    }

    let lines = run_arith_abi_queries("abi_repack", std::slice::from_ref(&batch));
    assert_trace_parity("QAbiRepack", &lines[0], &rust, &cases);
}
