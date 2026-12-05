//! Layer-local differential parity tests between the formal Bend 2.0.40 `arith_abi` model
//! (`test/bend/arith_abi/{arith_abi,trace}.bend`) and `zenon-common` (`math`, `types::bech32`).

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{I512, U256};
use zenon_common::types::bech32::convert_bits;
use zenon_common::types::{Address, ZenonTokenStandard};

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
    if let Ok(bin) = env::var("BEND_BIN") {
        if !bin.is_empty() {
            let p = PathBuf::from(bin);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(home) = env::var("BEND_HOME") {
        let p = PathBuf::from(home).join("bin/bend");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(home) = env::var("HOME") {
        let p = PathBuf::from(home).join(".bend/bin/bend");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn docker_image_exists(image: &str) -> bool {
    Command::new("docker")
        .args(["image", "inspect", image])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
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

fn run_arith_abi_queries(name: &str, batches: &[Vec<String>]) -> Vec<String> {
    let here = bend_dir();
    let scratch = ScratchDir::new(&format!("zenon_bend_arith_{name}")).expect("create scratch dir");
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
        let bin = native_bin.expect("native bend binary");
        Command::new(bin)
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
        "expected {} trace lines from bend, got {}",
        batches.len(),
        lines.len()
    );
    lines
}

fn bend_sint(v: i64) -> String {
    if v < 0 {
        format!("M.SInt{{M.Neg{{}}, {}n}}", v.unsigned_abs())
    } else {
        format!("M.SInt{{M.Pos{{}}, {v}n}}")
    }
}

fn bend_nat_list(vals: &[u8]) -> String {
    let items: Vec<String> = vals.iter().map(|&b| format!("{b}n")).collect();
    format!("[{}]", items.join(", "))
}

fn fmt_maybe_bytes(res: Option<Vec<u8>>) -> String {
    match res {
        None => "err".to_string(),
        Some(bs) => {
            let mut s = format!("ok {}", bs.len());
            for b in bs {
                s.push_str(&format!(" {b}"));
            }
            s
        }
    }
}

#[test]
fn bend_arith_abi_signed_div_and_rem_parity() {
    let mut batches = Vec::new();
    let mut rust_expected = Vec::new();

    for a in -15i64..=15 {
        let mut batch = Vec::new();
        let mut expected_parts = Vec::new();
        for b in 1u64..=6 {
            let sa = bend_sint(a);
            batch.push(format!("M.QFloorDiv{{{sa}, {b}n}}"));
            batch.push(format!("M.QTruncDiv{{{sa}, {b}n}}"));
            batch.push(format!("M.QFloorRem{{{sa}, {b}n}}"));

            let ra = I512::from_i64(a);
            let rb = I512::from_u64(b);
            let (fq, fr) = ra.euclidean_div_rem(rb).expect("non-zero divisor");
            let fq2 = ra.floor_div(rb).expect("non-zero divisor");
            assert_eq!(fq, fq2);
            let tq = ra.trunc_div(rb).expect("non-zero divisor");

            expected_parts.push(format!("fdiv {fq}"));
            expected_parts.push(format!("tdiv {tq}"));
            expected_parts.push(format!("frem {fr}"));
        }
        batches.push(batch);
        rust_expected.push(expected_parts.join(" | "));
    }

    let bend_lines = run_arith_abi_queries("div_rem", &batches);
    for (idx, (bend, rust)) in bend_lines.iter().zip(rust_expected.iter()).enumerate() {
        assert_eq!(
            bend, rust,
            "Bend vs Rust signed division parity mismatch on batch {idx}"
        );
    }
}

#[test]
fn bend_arith_abi_bech32_convert_and_payload_parity() {
    let convert_cases: Vec<(Vec<u8>, bool)> = vec![
        (vec![], true),
        (vec![], false),
        (vec![0], true),
        (vec![0], false),
        (vec![1], true),
        (vec![1], false),
        (vec![31], true),
        (vec![31], false),
        (vec![32], true),
        (vec![32], false),
        (vec![0, 0], true),
        (vec![0, 0], false),
        (vec![1, 0], true),
        (vec![1, 0], false),
        (vec![31, 31], true),
        (vec![31, 31], false),
        (vec![0, 1, 2, 3, 4, 5, 6, 7], true),
        (vec![0, 1, 2, 3, 4, 5, 6, 7], false),
        // 15-symbol ZTS payload (15*5 = 75 bits; pad=true -> 10 bytes, pad=false -> err)
        ((0u8..15).map(|i| i.wrapping_mul(3) % 32).collect(), true),
        ((0u8..15).map(|i| i.wrapping_mul(3) % 32).collect(), false),
        // 16-symbol ZTS payload (16*5 = 80 bits == 10 exact bytes)
        ((0u8..16).map(|i| i.wrapping_mul(5) % 32).collect(), true),
        ((0u8..16).map(|i| i.wrapping_mul(5) % 32).collect(), false),
        // 31-symbol Address payload (31*5 = 155 bits; pad=true -> 20 bytes, pad=false -> err)
        ((0u8..31).map(|i| i.wrapping_mul(7) % 32).collect(), true),
        ((0u8..31).map(|i| i.wrapping_mul(7) % 32).collect(), false),
        // 32-symbol Address payload (32*5 = 160 bits == 20 exact bytes)
        ((0u8..32).map(|i| i.wrapping_mul(11) % 32).collect(), true),
        ((0u8..32).map(|i| i.wrapping_mul(11) % 32).collect(), false),
    ];

    let mut batch_convert = Vec::new();
    let mut expected_convert = Vec::new();
    for (xs, pad) in &convert_cases {
        let pad_bend = if *pad { "True{}" } else { "False{}" };
        batch_convert.push(format!(
            "M.QBech32Convert{{{}, {pad_bend}}}",
            bend_nat_list(xs)
        ));
        let rust_res = convert_bits(xs, 5, 8, *pad).ok();
        expected_convert.push(format!("b32c {}", fmt_maybe_bytes(rust_res)));
    }

    let payload_cases: Vec<(Vec<u8>, usize)> = vec![
        // ZTS (want 10 bytes): 14 -> err, 15 -> ok, 16 -> ok, 17 -> err
        (vec![0u8; 14], 10),
        ((0u8..15).map(|i| i.wrapping_mul(3) % 32).collect(), 10),
        ((0u8..16).map(|i| i.wrapping_mul(5) % 32).collect(), 10),
        (vec![0u8; 17], 10),
        // Address (want 20 bytes): 30 -> err, 31 -> ok, 32 -> ok, 33 -> err
        (vec![0u8; 30], 20),
        ((0u8..31).map(|i| i.wrapping_mul(7) % 32).collect(), 20),
        ((0u8..32).map(|i| i.wrapping_mul(11) % 32).collect(), 20),
        (vec![0u8; 33], 20),
    ];

    let mut batch_payload = Vec::new();
    let mut expected_payload = Vec::new();
    for (xs, want_bytes) in &payload_cases {
        batch_payload.push(format!(
            "M.QBech32Payload{{{}, {want_bytes}n}}",
            bend_nat_list(xs)
        ));
        let rust_res = convert_bits(xs, 5, 8, true)
            .ok()
            .and_then(|bs| match *want_bytes {
                20 => Address::from_bytes(&bs).ok().map(|a| a.as_bytes().to_vec()),
                10 => ZenonTokenStandard::from_bytes(&bs)
                    .ok()
                    .map(|z| z.as_bytes().to_vec()),
                _ => None,
            });
        expected_payload.push(format!("b32p {}", fmt_maybe_bytes(rust_res)));
    }

    let batches = vec![batch_convert, batch_payload];
    let rust_expected = [expected_convert.join(" | "), expected_payload.join(" | ")];
    let bend_lines = run_arith_abi_queries("bech32", &batches);

    assert_eq!(bend_lines[0], rust_expected[0], "QBech32Convert mismatch");
    assert_eq!(bend_lines[1], rust_expected[1], "QBech32Payload mismatch");
}

#[test]
fn bend_arith_abi_wrap_mod_and_abi_u256_parity() {
    // Compare Bend Wrap.mod(x, 256) and Wrap.abi_u256(a, 256) against Rust U256::div_rem
    // and I512::to_u256_twos_complement()[31] (since (a mod 2^256) mod 2^8 == a mod 2^8).
    let base = 256u64;
    let mut batch_wmod = Vec::new();
    let mut expected_wmod = Vec::new();
    for x in [0u64, 1, 127, 128, 255, 256, 257, 511, 512, 777] {
        batch_wmod.push(format!("M.QWrapMod{{{x}n, {base}n}}"));
        let (_, rem) = U256::from_u64(x).div_rem(U256::from_u64(base));
        assert_eq!(rem.low_u64(), U256::from_u64(x).low_u64() & 0xff);
        expected_wmod.push(format!("wmod {}", rem.low_u64()));
    }

    let mut batch_u256 = Vec::new();
    let mut expected_u256 = Vec::new();
    for a in [
        -513i64, -257, -256, -255, -128, -7, -1, 0, 1, 7, 127, 255, 256, 257,
    ] {
        batch_u256.push(format!("M.QAbiU256{{{}, {base}n}}", bend_sint(a)));
        let word = I512::from_i64(a).to_u256_twos_complement();
        // Low byte of 256-bit two's-complement equals exact Euclidean residue mod 256.
        expected_u256.push(format!("u256 {}", word[31]));
    }

    let batches = vec![batch_wmod, batch_u256];
    let rust_expected = [expected_wmod.join(" | "), expected_u256.join(" | ")];
    let bend_lines = run_arith_abi_queries("wrap_u256", &batches);

    assert_eq!(bend_lines[0], rust_expected[0], "QWrapMod mismatch");
    assert_eq!(bend_lines[1], rust_expected[1], "QAbiU256 mismatch");
}
